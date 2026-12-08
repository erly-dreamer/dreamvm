#![forbid(unsafe_code)]

//! Typed native resource handles, owner-down registries, and finalizer helpers
//! backed directly by `dreamvm_core_heap::cold_resources` (`HDR_COLD_HANDLE`).
//!
//! This module implements the resource lifecycle contract over
//! [`ColdResourceTable`], [`SharedColdResourceTable`], [`HeapMut`], and
//! [`TurnRead`] without referencing the term layer:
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
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, Weak};

use dreamvm_core_heap::cold_resources::{
    ColdHandleId, ColdKind, ColdRef, ColdResourceLookupError, ColdResourceTable,
    FinalizerDrainStats, ResourceArc as HeapResourceArc, ResourceLayoutMeta, ResourceMonitor,
    SharedColdResourceTable, WeakColdRef, alloc_untracked_cold_handle_in_heap, read_cold_handle,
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
        // A label conversion may re-enter this registry (a custom
        // `Into<String>` that looks its type up again), so convert while only
        // the read guard is held; the standard `RwLock` is not reentrant and
        // converting under the write guard would deadlock. Only the
        // unregistered slow path pays the conversions.
        let (module, name) = (module.into(), name.into());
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
                module,
                name,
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
    ///
    /// Values are normalized to the encoded widths: `generation` wraps to its
    /// stored 14 bits and scheduler home is `0`; `local_id` fills the encoded
    /// 32-bit field exactly.
    #[inline(always)]
    #[must_use]
    pub const fn new(local_id: u32, generation: u16) -> Self {
        Self(RawWord::pid(local_id, generation))
    }

    /// Construct a [`CorePid`] with an explicit scheduler home index.
    ///
    /// Values are normalized to the encoded widths: `sched_home` wraps to its
    /// stored 10 bits and `generation` to its 14 bits; `local_id` fills the
    /// encoded 32-bit field exactly.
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
    ///
    /// Every constructor of this type stores a validated local PID word, so
    /// decoding cannot fail.
    ///
    /// # Panics
    ///
    /// Panics when the stored word does not decode as a local PID — an
    /// implementation invariant violation that no safe constructor can
    /// produce.
    #[inline(always)]
    #[must_use]
    pub const fn parts(self) -> LocalPidParts {
        match raw_word_to_local_pid(self.0) {
            Some(parts) => parts,
            None => panic!("CorePid holds a non-PID word"),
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
            parts.packed_serial(),
            creation,
        )
    }
}

// ---------------------------------------------------------------------------
// CoreOnOwnerDown, CoreResourceOwnerRegistry, & CoreResourceOwner
// ---------------------------------------------------------------------------

/// Read-only view of an exiting owner's exit reason supplied to `on_owner_down` hooks.
#[derive(Clone, Copy, Debug)]
pub struct ExitReasonView<'a> {
    reason: Option<&'a str>,
}

impl<'a> ExitReasonView<'a> {
    /// Construct a view over an optional exit-reason summary string.
    #[inline]
    #[must_use]
    pub const fn new(reason: Option<&'a str>) -> Self {
        Self { reason }
    }

    /// The exit-reason atom or summary text if available, or `"unknown"`.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &'a str {
        self.reason.unwrap_or("unknown")
    }
}

/// Execution context passed to 4-argument `#[resource(on_owner_down = ...)]` hooks.
pub struct OwnerDownCtx<'a> {
    owner: ErlyPid,
    reason: ExitReasonView<'a>,
    deregistered_fds: usize,
}

impl<'a> OwnerDownCtx<'a> {
    /// Construct a context for `owner` exiting with `reason`.
    #[must_use]
    pub const fn new(owner: ErlyPid, reason: ExitReasonView<'a>) -> Self {
        Self {
            owner,
            reason,
            deregistered_fds: 0,
        }
    }

    /// Return the exiting owner's canonical [`Pid`](erly_symbols::Pid).
    #[inline]
    #[must_use]
    pub fn owner(&self) -> ErlyPid {
        self.owner.clone()
    }

    /// Return the exiting owner's [`ExitReasonView`].
    #[inline]
    #[must_use]
    pub const fn reason(&self) -> ExitReasonView<'a> {
        self.reason
    }

    /// Record an I/O descriptor deregistration performed during owner-down cleanup.
    pub fn deregister_io<F: ?Sized>(&mut self, _fd: &F) {
        self.deregistered_fds = self.deregistered_fds.saturating_add(1);
    }

    /// Number of [`Self::deregister_io`] calls recorded during this hook invocation.
    #[inline]
    #[must_use]
    pub const fn deregistered_io_count(&self) -> usize {
        self.deregistered_fds
    }
}

/// Adapter trait allowing `#[resource(on_owner_down = path)]` to accept `fn(&Self)`,
/// `fn(&Self, Pid)`, or `fn(&Self, &mut OwnerDownCtx<'_>, Pid, ExitReasonView<'_>)`.
pub trait IntoOwnerDownHook<T: ?Sized, Marker> {
    /// Invoke the owner-down hook on `value`.
    fn call_owner_down(&self, value: &T, ctx: &mut OwnerDownCtx<'_>, owner: ErlyPid);
}

#[doc(hidden)]
pub struct HookArity0;
#[doc(hidden)]
pub struct HookArity1;
#[doc(hidden)]
pub struct HookArity3;

impl<T: ?Sized, F: Fn(&T)> IntoOwnerDownHook<T, HookArity0> for F {
    fn call_owner_down(&self, value: &T, _ctx: &mut OwnerDownCtx<'_>, _owner: ErlyPid) {
        (self)(value);
    }
}

impl<T: ?Sized, F: Fn(&T, ErlyPid)> IntoOwnerDownHook<T, HookArity1> for F {
    fn call_owner_down(&self, value: &T, _ctx: &mut OwnerDownCtx<'_>, owner: ErlyPid) {
        (self)(value, owner);
    }
}

impl<T: ?Sized, F> IntoOwnerDownHook<T, HookArity3> for F
where
    F: for<'a, 'b> Fn(&T, &'a mut OwnerDownCtx<'b>, ErlyPid, ExitReasonView<'b>),
{
    fn call_owner_down(&self, value: &T, ctx: &mut OwnerDownCtx<'_>, owner: ErlyPid) {
        let reason = ctx.reason();
        (self)(value, ctx, owner, reason);
    }
}

#[doc(hidden)]
#[inline]
pub fn dispatch_owner_down_hook<T: ?Sized, Marker, H: IntoOwnerDownHook<T, Marker>>(
    hook: H,
    value: &T,
    ctx: &mut OwnerDownCtx<'_>,
    owner: ErlyPid,
) {
    hook.call_owner_down(value, ctx, owner);
}

/// Optional hook invoked during a process's exit sweep for resources tracked via
/// [`CoreResource::new_owned`], [`CoreResource::track_owner`], or `#[resource(on_owner_down = ...)]`.
pub trait CoreOnOwnerDown: NifResource {
    /// Release or abort external state tied to the exiting `owner` process.
    ///
    /// Invoked at most once per registration inside [`CaughtDispatch`] +
    /// `catch_unwind`. Panics are contained and never abort the exit sweep.
    fn on_owner_down(&self, owner: ErlyPid);

    /// Context-carrying entry point invoked by the owner registry; defaults to [`Self::on_owner_down`].
    fn on_owner_down_with_ctx(&self, _ctx: &mut OwnerDownCtx<'_>, owner: ErlyPid) {
        self.on_owner_down(owner);
    }
}

trait ErasedCoreOwnerDownHook: Send + Sync {
    fn resource_label(&self) -> &'static str;
    fn is_live_open(&self) -> bool;
    fn fire_owner_down(&self, owner: ErlyPid, reason: Option<&str>);
}

/// The registered hooks of each process that has any.
#[derive(Default)]
struct OwnerBuckets {
    /// Hook ids are unique across the registry. A resource can outlive its
    /// owner and still hold that registration when the pid is reused, and its
    /// id then names no hook of the new process.
    next_hook_id: u64,
    by_owner: HashMap<RawWord, HashMap<u64, Arc<dyn ErasedCoreOwnerDownHook>>>,
}

struct CoreOwnerLease {
    alive: AtomicBool,
}

impl CoreOwnerLease {
    fn new(alive: bool) -> Arc<Self> {
        Arc::new(Self {
            alive: AtomicBool::new(alive),
        })
    }

    fn revoke(&self) {
        self.alive.store(false, Ordering::Release);
    }
}

/// The last few generations swept from one process-table slot, newest first.
///
/// Only an exact match counts as exited. Generations wrap, and a slot can pass
/// through many of them without a sweep, so their order says nothing about
/// which came first. Keeping more than one lets a repeated sweep of an earlier
/// process arrive late without displacing the record of a newer one.
#[derive(Default)]
struct SweptGenerations([Option<u16>; 4]);

impl SweptGenerations {
    fn contains(&self, generation: u16) -> bool {
        self.0.contains(&Some(generation))
    }

    fn record(&mut self, generation: u16) {
        if !self.contains(generation) {
            self.0.rotate_right(1);
            self.0[0] = Some(generation);
        }
    }

    fn forget(&mut self, generation: u16) {
        for slot in &mut self.0 {
            if *slot == Some(generation) {
                *slot = None;
            }
        }
    }
}

#[derive(Default)]
struct OwnerLeases {
    live: HashMap<RawWord, Arc<CoreOwnerLease>>,
    /// Recent exits of each process-table slot, keyed by scheduler home and
    /// slot. Slots are reused, so this is bounded by the VM's peak process
    /// count, not by how many processes have exited.
    exited: HashMap<(u16, u32), SweptGenerations>,
}

impl OwnerLeases {
    fn has_exited(&self, pid: CorePid) -> bool {
        let parts = pid.parts();
        self.exited
            .get(&(parts.sched_home(), parts.local_id()))
            .is_some_and(|swept| swept.contains(parts.generation()))
    }

    /// Records the exit of `pid` and revokes its lease. Revoking before the
    /// caller releases the lock means a sweep that finds no lease can rely on
    /// the old capabilities being dead.
    fn sweep(&mut self, pid: CorePid) {
        let parts = pid.parts();
        self.exited
            .entry((parts.sched_home(), parts.local_id()))
            .or_default()
            .record(parts.generation());
        if let Some(lease) = self.live.remove(&pid.raw()) {
            lease.revoke();
        }
    }

    /// Forgets an exit of `pid` and revokes the lease of any earlier process
    /// under it. The new process gets its own lease, which a late
    /// [`Self::discard`] of the old one leaves alone.
    fn mark_born(&mut self, pid: CorePid) {
        let parts = pid.parts();
        if let Some(swept) = self.exited.get_mut(&(parts.sched_home(), parts.local_id())) {
            swept.forget(parts.generation());
        }
        if let Some(lease) = self.live.remove(&pid.raw()) {
            lease.revoke();
        }
    }

    /// Revokes `lease` and stops tracking it, unless `pid` has another lease by now.
    fn discard(&mut self, pid: CorePid, lease: &Arc<CoreOwnerLease>) {
        lease.revoke();
        if self
            .live
            .get(&pid.raw())
            .is_some_and(|current| Arc::ptr_eq(current, lease))
        {
            self.live.remove(&pid.raw());
        }
    }
}

/// Reports whether a local pid names a process that is alive right now.
pub type PidLivenessHook = Arc<dyn Fn(RawWord) -> bool + Send + Sync>;

/// Per-VM registry of process-owned resources for deterministic exit-sweep cleanup.
///
/// Each registration fires at most once per sweep, but the order in which the
/// hooks of one owner run within a sweep is unspecified (the bucket is a hash
/// map and hooks are dispatched outside the registry lock).
pub struct CoreResourceOwnerRegistry {
    domain: CoreVmDomainId,
    stopped: AtomicBool,
    node_identity: RwLock<(erly_symbols::Atom, u32)>,
    buckets: Mutex<OwnerBuckets>,
    leases: Mutex<OwnerLeases>,
    pid_liveness: RwLock<Option<PidLivenessHook>>,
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
            node_identity: RwLock::new((erly_symbols::Atom::from_static("nonode@nohost"), 0)),
            buckets: Mutex::new(OwnerBuckets::default()),
            leases: Mutex::new(OwnerLeases::default()),
            pid_liveness: RwLock::new(None),
        }
    }

    /// Update the VM's canonical node atom and creation stamped on [`Pid`](erly_symbols::Pid)
    /// values delivered to [`CoreOnOwnerDown::on_owner_down`].
    pub fn set_node_identity(&self, node: erly_symbols::Atom, creation: u32) {
        *self
            .node_identity
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (node, creation);
    }

    /// Update the VM's incarnation creation while preserving the configured node atom.
    pub fn set_creation(&self, creation: u32) {
        let mut guard = self
            .node_identity
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.1 = creation;
    }

    #[inline]
    fn resolve_erly_pid(&self, owner: CorePid) -> ErlyPid {
        let parts = owner.parts();
        let (node, creation) = self
            .node_identity
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        ErlyPid::new(node, parts.local_id(), parts.packed_serial(), creation)
    }

    /// Return this registry's VM domain identifier.
    #[inline(always)]
    #[must_use]
    pub fn domain(&self) -> CoreVmDomainId {
        self.domain
    }

    /// Install the VM's authoritative process-liveness check for
    /// [`Self::owner_for`], or remove it with `None`.
    ///
    /// The hook must report a process alive from before its first
    /// [`Self::owner_for`] call until it exits. It runs with no registry lock
    /// held, may be called from several threads at once, and must not panic.
    pub fn set_pid_liveness_hook(&self, hook: Option<PidLivenessHook>) {
        let previous = {
            let mut slot = self
                .pid_liveness
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::replace(&mut *slot, hook)
        };
        drop(previous);
    }

    /// Declare that a new process starts under `pid`, forgetting an earlier
    /// exit of the same pid and revoking every capability minted for it so far.
    ///
    /// Pids repeat once a process-table slot has used all its generations. The
    /// registry notices that by itself as long as several other processes of
    /// the slot were swept in between; a VM that can release slots without a
    /// sweep calls this when it reserves the pid, before the liveness hook
    /// reports the process alive and before its first [`Self::owner_for`].
    pub fn mark_owner_born(&self, pid: CorePid) {
        lock_unpoisoned(&self.leases).mark_born(pid);
    }

    /// Mint an owner capability for `pid` bound to `self`.
    ///
    /// The capability is already revoked once the VM has stopped, after
    /// [`Self::fire_owner_down`] swept `pid`, or when the hook from
    /// [`Self::set_pid_liveness_hook`] reports `pid` dead: registering a
    /// resource with it returns [`ResourceOwnerError::VmStopped`] or
    /// [`ResourceOwnerError::OwnerExited`].
    ///
    /// Without a liveness hook the registry remembers only the last few exits
    /// of each process-table slot, so the pid of a process that exited longer
    /// ago counts as live.
    #[must_use]
    pub fn owner_for(self: &Arc<Self>, pid: CorePid) -> CoreResourceOwner {
        let lease = {
            let mut leases = lock_unpoisoned(&self.leases);
            // `stop_vm` sets `stopped` before it revokes the leases under this
            // lock, so a live lease minted here is always revoked by it.
            if self.stopped.load(Ordering::Acquire) || leases.has_exited(pid) {
                CoreOwnerLease::new(false)
            } else {
                Arc::clone(
                    leases
                        .live
                        .entry(pid.raw())
                        .or_insert_with(|| CoreOwnerLease::new(true)),
                )
            }
        };
        // Probing after the lease is tracked leaves no gap: a process that is
        // still alive now will find the lease when its exit is swept.
        if lease.alive.load(Ordering::Acquire) && !self.pid_is_alive(pid) {
            lock_unpoisoned(&self.leases).discard(pid, &lease);
        }
        CoreResourceOwner {
            pid,
            domain: self.domain,
            registry: Arc::downgrade(self),
            lease,
        }
    }

    /// The liveness hook's answer for `pid`; `true` without a hook.
    fn pid_is_alive(&self, pid: CorePid) -> bool {
        let hook = self
            .pid_liveness
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        hook.is_none_or(|is_alive| is_alive(pid.raw()))
    }

    /// Mark the VM stopped so subsequent owner registrations return
    /// [`ResourceOwnerError::VmStopped`].
    pub fn stop_vm(&self) {
        self.stopped.store(true, Ordering::Release);
        let drained_buckets = std::mem::take(&mut lock_unpoisoned(&self.buckets).by_owner);
        drop(drained_buckets);
        let mut leases = lock_unpoisoned(&self.leases);
        for lease in leases.live.values() {
            lease.revoke();
        }
        *leases = OwnerLeases::default();
    }

    /// Fire all live [`CoreOnOwnerDown`] hooks registered under `owner` and
    /// revoke `owner`. Capabilities minted for it before or after the sweep are
    /// dead, so late async registrations fail with
    /// [`ResourceOwnerError::OwnerExited`].
    ///
    /// Hooks execute outside the registry lock inside [`CaughtDispatch`] +
    /// `catch_unwind`. Returns the number of live hook dispatches attempted;
    /// a dispatch whose resource was concurrently closed or poisoned, or
    /// whose type carries no owner-down hook, performs no user callback but
    /// still counts.
    pub fn fire_owner_down(&self, owner: CorePid) -> usize {
        self.fire_owner_down_with_reason(owner, None)
    }

    /// Fire all live owner-down hooks registered under `owner`, passing `reason`
    /// into [`OwnerDownCtx`], and revoke `owner`. Returns the number of live
    /// hook dispatches attempted, as [`Self::fire_owner_down`] documents.
    pub fn fire_owner_down_with_reason(&self, owner: CorePid, reason: Option<&str>) -> usize {
        lock_unpoisoned(&self.leases).sweep(owner);
        let bucket = lock_unpoisoned(&self.buckets).by_owner.remove(&owner.raw());
        let Some(bucket) = bucket else {
            return 0;
        };
        let hooks: Vec<Arc<dyn ErasedCoreOwnerDownHook>> =
            bucket.into_values().filter(|h| h.is_live_open()).collect();
        if hooks.is_empty() {
            return 0;
        }
        let erly_owner = self.resolve_erly_pid(owner);
        let mut fired = 0usize;
        for hook in hooks {
            fired += 1;
            let pid_clone = erly_owner.clone();
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let _caught = CaughtDispatch::new();
                hook.fire_owner_down(pid_clone, reason);
            }));
        }
        fired
    }

    /// Snapshot live open resource counts grouped by `NifResource::RESOURCE_NAME`
    /// for `owner` (`dreamvm_native:info(Pid)` `held_resources`).
    #[must_use]
    pub fn held_resources_for(&self, owner: CorePid) -> Vec<(&'static str, usize)> {
        let hooks: Vec<Arc<dyn ErasedCoreOwnerDownHook>> = {
            let buckets = lock_unpoisoned(&self.buckets);
            let Some(bucket) = buckets.by_owner.get(&owner.raw()) else {
                return Vec::new();
            };
            bucket.values().cloned().collect()
        };
        let mut counts: std::collections::BTreeMap<&'static str, usize> =
            std::collections::BTreeMap::new();
        for hook in hooks {
            if hook.is_live_open() {
                let label = hook.resource_label();
                if !label.is_empty() {
                    *counts.entry(label).or_insert(0) += 1;
                }
            }
        }
        counts.into_iter().collect()
    }

    fn register_hook(
        self: &Arc<Self>,
        owner: &CoreResourceOwner,
        hook: Arc<dyn ErasedCoreOwnerDownHook>,
    ) -> Result<CoreOwnerRegistration, ResourceOwnerError> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(ResourceOwnerError::VmStopped);
        }
        if !owner.lease.alive.load(Ordering::Acquire) {
            return Err(ResourceOwnerError::OwnerExited);
        }
        let mut buckets = lock_unpoisoned(&self.buckets);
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
        buckets.next_hook_id += 1;
        let hook_id = buckets.next_hook_id;
        buckets
            .by_owner
            .entry(owner.pid.raw())
            .or_default()
            .insert(hook_id, hook);
        Ok(CoreOwnerRegistration {
            registry: Arc::downgrade(self),
            owner_raw: owner.pid.raw(),
            hook_id,
        })
    }

    fn unregister_hook(&self, owner_raw: RawWord, hook_id: u64) {
        let mut buckets = lock_unpoisoned(&self.buckets);
        let Some(bucket) = buckets.by_owner.get_mut(&owner_raw) else {
            return;
        };
        let removed = bucket.remove(&hook_id);
        if bucket.is_empty() {
            buckets.by_owner.remove(&owner_raw);
        }
        // Dropping a hook can drop its resource, which may unregister another.
        drop(buckets);
        drop(removed);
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
    static CURRENT_ACTIVE_ACTOR_PID_RAW: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

/// Stack guard restoring the previous active actor PID raw word on `Drop`.
///
/// Each guard restores the value it replaced, so nested guards must drop
/// innermost first; keep the guard in a local of the scope it covers. It
/// restores the thread that created it, so it cannot move to another thread:
///
/// ```compile_fail,E0277
/// let guard = dreamvm_resources::core_resource::enter_active_actor_pid(0);
/// std::thread::spawn(move || drop(guard));
/// ```
pub struct ActiveActorPidGuard {
    prev: u64,
    _not_send: PhantomData<*const ()>,
}

impl Drop for ActiveActorPidGuard {
    #[inline(always)]
    fn drop(&mut self) {
        let prev = self.prev;
        CURRENT_ACTIVE_ACTOR_PID_RAW.with(|c| c.set(prev));
    }
}

/// Bind `raw_pid` as the active actor PID for `#[bif]` calls that construct
/// owner-tracked `#[resource(on_owner_down = ...)]` values (`1` `Cell<u64>` write, `0` allocs).
#[inline(always)]
#[must_use]
pub fn enter_active_actor_pid(raw_pid: u64) -> ActiveActorPidGuard {
    let prev = CURRENT_ACTIVE_ACTOR_PID_RAW.with(|c| c.replace(raw_pid));
    ActiveActorPidGuard {
        prev,
        _not_send: PhantomData,
    }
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
    /// scheduler slot or active `#[bif]` call, if any.
    #[must_use]
    pub fn current() -> Option<Self> {
        if let Some(explicit) = SAFE_CURRENT_CORE_OWNER.with(|slot| slot.borrow().clone()) {
            return Some(explicit);
        }
        let raw_pid = CURRENT_ACTIVE_ACTOR_PID_RAW.with(core::cell::Cell::get);
        if raw_pid == 0 {
            return None;
        }
        let cpid = CorePid::from_raw(RawWord(raw_pid))?;
        let vm_ctx = crate::vm_settings::current_context()?;
        Some(vm_ctx.owners().owner_for(cpid))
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

/// Which owner registration may still run the resource's owner-down hook.
///
/// Every registration has its own sequence number. A rebind announces its number
/// as `pending` before the registry can see its hook, so a sweep that finds
/// the hook at once can already claim it.
#[derive(Default)]
struct OwnerClaimState {
    closed: bool,
    active_seq: Option<u64>,
    pending_seq: Option<u64>,
    next_seq: u64,
}

impl OwnerClaimState {
    fn begin_rebind(&mut self) -> Option<u64> {
        if self.closed {
            return None;
        }
        self.next_seq += 1;
        self.pending_seq = Some(self.next_seq);
        self.pending_seq
    }

    /// Drops a rebind the registry refused; the active registration stays.
    fn abort_rebind(&mut self, seq: u64) {
        if self.pending_seq == Some(seq) {
            self.pending_seq = None;
        }
    }

    /// Promotes the rebind unless a close or an owner-down claim came first.
    fn commit_rebind(&mut self, seq: u64) -> bool {
        let wins = !self.closed && self.pending_seq == Some(seq);
        if wins {
            self.active_seq = self.pending_seq.take();
        }
        wins
    }

    fn may_fire(&self, seq: u64) -> bool {
        !self.closed && (self.active_seq == Some(seq) || self.pending_seq == Some(seq))
    }

    /// Takes the one right to run the hook, ending every registration.
    fn try_claim(&mut self, seq: u64) -> bool {
        let wins = self.may_fire(seq);
        if wins {
            self.active_seq = None;
            self.pending_seq = None;
        }
        wins
    }
}

/// Lock order: `owner_registration`, then `claim_gate` or the registry's
/// buckets. Both of those are leaves: neither is held while taking another
/// lock. No path holds `owner_registration` while it takes `value`, whose
/// holder runs user code that may rebind or inspect the resource.
#[repr(C)]
#[doc(hidden)]
pub struct CoreResourceInner<T: ResourceState> {
    value: Mutex<Option<T>>,
    poisoned: AtomicBool,
    type_name: &'static str,
    resource_label: &'static str,
    layout: ResourceLayoutMeta,
    count: Option<&'static AtomicUsize>,
    leaked_count: Option<&'static AtomicUsize>,
    owner_registration: Mutex<Option<CoreOwnerRegistration>>,
    claim_gate: Mutex<OwnerClaimState>,
    /// Lock-free copy of [`OwnerClaimState::closed`].
    closed: AtomicBool,
    links: Mutex<Links>,
}

static GLOBAL_PANICKED_DESTRUCTORS: AtomicUsize = AtomicUsize::new(0);
static RECENT_PANICKED_DESTRUCTOR_TYPES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Total number of resource destructors across the host process whose `Drop`
/// panicked and was contained without aborting the VM.
#[must_use]
pub fn total_leaked_destructors() -> usize {
    GLOBAL_PANICKED_DESTRUCTORS.load(Ordering::Relaxed)
}

/// Recent `std::any::type_name::<T>()` labels for destructors that panicked inside `Drop`.
#[must_use]
pub fn recent_panicked_destructors() -> Vec<&'static str> {
    RECENT_PANICKED_DESTRUCTOR_TYPES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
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
            poisoned: AtomicBool::new(false),
            type_name: rust_type,
            resource_label: "",
            layout,
            count: None,
            leaked_count: None,
            owner_registration: Mutex::new(None),
            claim_gate: Mutex::new(OwnerClaimState::default()),
            closed: AtomicBool::new(false),
            links: Mutex::new(Links::default()),
        }
    }

    fn new_counted(
        value: T,
        resource_label: &'static str,
        default_layout_hash: u64,
        count: &'static AtomicUsize,
        leaked_count: &'static AtomicUsize,
    ) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        let rust_type = std::any::type_name::<T>();
        let mut layout = crate::nif_resource::dev_resource_layout_for_rust_type(rust_type)
            .unwrap_or_else(|| ResourceLayoutMeta::new(resource_label, default_layout_hash, 0));
        layout.size = core::mem::size_of::<Self>();
        layout.align = core::mem::align_of::<Self>();
        Self {
            value: Mutex::new(Some(value)),
            poisoned: AtomicBool::new(false),
            type_name: rust_type,
            resource_label,
            layout,
            count: Some(count),
            leaked_count: Some(leaked_count),
            owner_registration: Mutex::new(None),
            claim_gate: Mutex::new(OwnerClaimState::default()),
            closed: AtomicBool::new(false),
            links: Mutex::new(Links::default()),
        }
    }

    fn is_closed(&self) -> bool {
        if self.poisoned.load(Ordering::Acquire) {
            return true;
        }
        self.value
            .lock()
            .map(|guard| guard.is_none())
            .unwrap_or(true)
    }

    /// Closed state read without blocking on the value lock. A poisoned lock
    /// reports closed, matching blocking access; only a contended lock yields
    /// `None`, so diagnostic formatting can skip the field instead of
    /// deadlocking on a typed access held by the same thread.
    fn try_is_closed(&self) -> Option<bool> {
        if self.poisoned.load(Ordering::Acquire) {
            return Some(true);
        }
        match self.value.try_lock() {
            Ok(guard) => Some(guard.is_none()),
            Err(std::sync::TryLockError::Poisoned(_)) => Some(true),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// Whether owner tracking is over: the resource closed, or a panic poisoned
    /// its value. Takes no lock, so it is safe while a value callback runs.
    fn owner_tracking_ended(&self) -> bool {
        self.closed.load(Ordering::Acquire)
            || self.poisoned.load(Ordering::Acquire)
            || self.value.is_poisoned()
    }

    /// Registers the hook `make_hook` builds for a new sequence number with
    /// `owner`, replacing the previous registration. A no-op once tracking ended.
    fn bind_owner(
        &self,
        owner: &CoreResourceOwner,
        make_hook: impl FnOnce(u64) -> Arc<dyn ErasedCoreOwnerDownHook>,
    ) -> Result<(), ResourceOwnerError> {
        if self.owner_tracking_ended() {
            return Ok(());
        }
        let registry = owner.upgrade_registry()?;
        let (lost, previous) = {
            let mut registration = lock_unpoisoned(&self.owner_registration);
            let Some(seq) = lock_unpoisoned(&self.claim_gate).begin_rebind() else {
                return Ok(());
            };
            let next = match registry.register_hook(owner, make_hook(seq)) {
                Ok(next) => next,
                Err(error) => {
                    lock_unpoisoned(&self.claim_gate).abort_rebind(seq);
                    return Err(error);
                }
            };
            #[cfg(test)]
            tests::run_before_commit();
            if lock_unpoisoned(&self.claim_gate).commit_rebind(seq) {
                (None, registration.replace(next))
            } else {
                // A claim ended the previous registration too.
                (Some(next), registration.take())
            }
        };
        for stale in [lost, previous].into_iter().flatten() {
            stale.unregister();
        }
        Ok(())
    }

    /// Ends owner tracking for good and removes the registration.
    fn close_owner_tracking(&self) {
        let previous = {
            let mut registration = lock_unpoisoned(&self.owner_registration);
            let mut claims = lock_unpoisoned(&self.claim_gate);
            claims.closed = true;
            claims.active_seq = None;
            claims.pending_seq = None;
            self.closed.store(true, Ordering::Release);
            drop(claims);
            registration.take()
        };
        if let Some(previous) = previous {
            previous.unregister();
        }
    }

    fn may_fire_owner_down(&self, seq: u64) -> bool {
        !self.owner_tracking_ended() && lock_unpoisoned(&self.claim_gate).may_fire(seq)
    }

    fn try_claim_owner_down(&self, seq: u64) -> bool {
        !self.owner_tracking_ended() && lock_unpoisoned(&self.claim_gate).try_claim(seq)
    }

    /// Runs `hook` on the open value if registration `seq` wins the claim.
    fn run_owner_down(
        &self,
        seq: u64,
        owner: ErlyPid,
        reason: Option<&str>,
        hook: impl FnOnce(&T, &mut OwnerDownCtx<'_>, ErlyPid),
    ) {
        if !self.try_claim_owner_down(seq) {
            return;
        }
        let Ok(guard) = self.value.lock() else {
            return;
        };
        if let Some(value) = guard.as_ref() {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let _caught = CaughtDispatch::new();
                let mut ctx = OwnerDownCtx::new(owner.clone(), ExitReasonView::new(reason));
                hook(value, &mut ctx, owner);
            }));
        }
    }

    fn take_for_retirement(&self) -> Option<T> {
        self.close_owner_tracking();
        if self.poisoned.load(Ordering::Acquire) {
            return None;
        }
        match self.value.lock() {
            Ok(mut guard) => guard.take(),
            Err(_) => {
                self.poisoned.store(true, Ordering::Release);
                None
            }
        }
    }

    fn take_for_close(&self) -> Option<T> {
        self.close_owner_tracking();
        match self.value.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => {
                self.poisoned.store(true, Ordering::Release);
                poisoned.into_inner().take()
            }
        }
    }

    fn force_close(&self) {
        drop_caught_with_dispatch(self.take_for_close(), self.leaked_count, self.type_name);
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
        drop_caught_with_dispatch(taken, self.leaked_count, self.type_name);
        if let Some(count) = self.count {
            count.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Hook of an ambient registration; runs `#[resource(on_owner_down = ...)]` if
/// the type has one.
struct AutoNifOwnerHook<T: NifResource> {
    target: WeakCoreResourceBacking<T>,
    seq: u64,
}

impl<T: NifResource> ErasedCoreOwnerDownHook for AutoNifOwnerHook<T> {
    fn resource_label(&self) -> &'static str {
        T::RESOURCE_NAME
    }

    fn is_live_open(&self) -> bool {
        self.target.may_fire_owner_down(self.seq)
    }

    fn fire_owner_down(&self, owner: ErlyPid, reason: Option<&str>) {
        // The strong backing outlives the hook call, so a last-handle drop on
        // another thread cannot free `T` under it.
        let Some(pinned) = self.target.upgrade() else {
            return;
        };
        let inner = pinned.inner_ref();
        if T::HAS_OWNER_DOWN {
            inner.run_owner_down(self.seq, owner, reason, T::invoke_auto_owner_down);
        } else {
            // No callback to run, but the exit still ends a pending rebind.
            inner.try_claim_owner_down(self.seq);
        }
    }
}

/// Hook of an explicit [`CoreResource::track_owner`] registration.
struct ExplicitOwnerHook<T: CoreOnOwnerDown> {
    target: WeakCoreResourceBacking<T>,
    seq: u64,
}

impl<T: CoreOnOwnerDown> ErasedCoreOwnerDownHook for ExplicitOwnerHook<T> {
    fn resource_label(&self) -> &'static str {
        T::RESOURCE_NAME
    }

    fn is_live_open(&self) -> bool {
        self.target.may_fire_owner_down(self.seq)
    }

    fn fire_owner_down(&self, owner: ErlyPid, reason: Option<&str>) {
        // Pinned for the same reason as in `AutoNifOwnerHook`.
        if let Some(pinned) = self.target.upgrade() {
            pinned
                .inner_ref()
                .run_owner_down(self.seq, owner, reason, T::on_owner_down_with_ctx);
        }
    }
}

fn drop_caught_with_dispatch<T: Send + 'static>(
    taken: Option<T>,
    leaked_count: Option<&'static AtomicUsize>,
    type_name: &'static str,
) {
    if let Some(value) = taken {
        let res = catch_unwind(AssertUnwindSafe(move || {
            let _caught = CaughtDispatch::new();
            drop(value);
        }));
        if res.is_err() {
            GLOBAL_PANICKED_DESTRUCTORS.fetch_add(1, Ordering::Relaxed);
            if let Some(counter) = leaked_count {
                counter.fetch_add(1, Ordering::Relaxed);
            }
            let mut log = RECENT_PANICKED_DESTRUCTOR_TYPES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if log.len() >= 64 {
                log.remove(0);
            }
            log.push(type_name);
        }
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

    fn downgrade(&self) -> WeakCoreResourceBacking<T> {
        match self {
            Self::Local(arc) => WeakCoreResourceBacking::Local(Arc::downgrade(arc)),
            Self::Reborrowed {
                erased,
                stored_layout,
                reborrow,
            } => WeakCoreResourceBacking::Reborrowed {
                erased: Arc::downgrade(erased),
                stored_layout: *stored_layout,
                reborrow: *reborrow,
            },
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

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The custody that Rust handles hold on an object's [`SharedColdResourceTable`]
/// slots: at most one [`ColdRef`] per table. Every handle of one object shares
/// the one hold, so a slot, and with it the object's BEAM identity in that
/// table, lives for as long as Rust holds the object. This is OTP's
/// `enif_keep_resource`: native holders count like terms do.
struct RustHold {
    keeps: Mutex<Vec<ColdRef>>,
}

/// Locators the object keeps for its hold and for every slot it was published
/// in. When the last handle drops, the hold goes with it; a handle created later
/// from a term starts a new hold that adopts each slot still alive.
///
/// Lock order is `links` then `keeps`. No table call runs and no [`ColdRef`]
/// drops while either is held.
#[derive(Default)]
struct Links {
    hold: Weak<RustHold>,
    slots: Vec<WeakColdRef>,
}

/// What vouches for the object when a handle is built.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Voucher {
    /// The caller holds the object strongly.
    Strong,
    /// Only a weak locator: the object lives only while a hold or a live slot does.
    Weak,
}

/// Typed, reference-counted resource handle for any `Send + Sync + 'static`
/// value, with no term-layer dependency.
///
/// Construction owns the value in a local shared allocation; encoding the
/// resource into a [`SharedColdResourceTable`] publishes the `HDR_COLD_HANDLE`
/// slot that BEAM terms name. Encoding one resource into a table yields the
/// same BEAM term every time while the resource lives there: while a handle
/// exists, or while some term for it does.
pub struct CoreResource<T: ResourceState> {
    inner: CoreResourceBacking<T>,
    hold: Arc<RustHold>,
}

impl<T: ResourceState> Clone for CoreResource<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            hold: Arc::clone(&self.hold),
        }
    }
}

impl<T: ResourceState> CoreResource<T> {
    /// Builds a handle for a caller that holds the object strongly: a new
    /// value, the payload of a live slot, or a keep.
    fn attach(inner: CoreResourceBacking<T>) -> Self {
        let hold = Self::join_or_adopt(&inner, Voucher::Strong)
            .expect("a strong voucher always yields a hold");
        Self { inner, hold }
    }

    /// Joins the object's live hold, or publishes a new one that adopts every
    /// slot of the object still alive. A weak voucher yields nothing unless a
    /// hold exists or one of those slots is still current in its table, and
    /// then publishes nothing, so no other thread can join a hold for a dead
    /// object. A term for an explicitly retired slot does not count.
    fn join_or_adopt(inner: &CoreResourceBacking<T>, voucher: Voucher) -> Option<Arc<RustHold>> {
        let links = &inner.inner_ref().links;
        let mut keeps = {
            let mut links = lock_unpoisoned(links);
            if let Some(hold) = links.hold.upgrade() {
                return Some(hold);
            }
            let keeps: Vec<ColdRef> = links
                .slots
                .iter()
                .filter_map(WeakColdRef::upgrade)
                .collect();
            if voucher == Voucher::Strong {
                return Some(Self::publish_hold(&mut links, keeps));
            }
            keeps
        };
        // The table lookups run with `links` released; discard retired handles before republishing.
        keeps.retain(ColdRef::is_current);
        if keeps.is_empty() {
            return None;
        }
        let mut guard = lock_unpoisoned(links);
        match guard.hold.upgrade() {
            Some(hold) => {
                drop(guard);
                drop(keeps);
                Some(hold)
            }
            None => Some(Self::publish_hold(&mut guard, keeps)),
        }
    }

    fn publish_hold(links: &mut Links, keeps: Vec<ColdRef>) -> Arc<RustHold> {
        links.slots.retain(|slot| !slot.is_dead());
        let hold = Arc::new(RustHold {
            keeps: Mutex::new(keeps),
        });
        links.hold = Arc::downgrade(&hold);
        hold
    }

    /// The custody naming this resource in `table`, for writing a BEAM term.
    ///
    /// Every call returns a custody of the same slot while the resource lives
    /// in `table`, so every BEAM term for one resource is equal, as OTP requires
    /// of NIF resource terms. The first call, or the first after
    /// [`SharedColdResourceTable::retire_handle`] retired the slot, allocates it.
    pub fn shared_cold_ref(&self, table: &SharedColdResourceTable) -> ColdRef {
        let table_id = table.table_id();
        let (kept, dropped_tables) = {
            let mut keeps = lock_unpoisoned(&self.hold.keeps);
            let dropped_tables: Vec<ColdRef> =
                keeps.extract_if(.., |keep| keep.table_dropped()).collect();
            let kept = keeps
                .iter()
                .find(|keep| keep.table_id() == table_id)
                .cloned();
            (kept, dropped_tables)
        };
        drop(dropped_tables);
        match kept {
            Some(kept) if table.is_live(kept.id()) => kept,
            stale => {
                let fresh = self.alloc_in_shared_cold_table(table);
                self.publish(table_id, stale, fresh)
            }
        }
    }

    /// Publishes `fresh` as the object's slot in table `table_id` unless another
    /// thread published one since this thread saw `stale` (`None` when it saw
    /// no slot). Returns the published slot; a losing `fresh` is dropped, which
    /// retires its slot before any term could name it.
    fn publish(&self, table_id: usize, stale: Option<ColdRef>, fresh: ColdRef) -> ColdRef {
        let mut released = Vec::new();
        let published = {
            let mut links = lock_unpoisoned(&self.inner.inner_ref().links);
            let mut keeps = lock_unpoisoned(&self.hold.keeps);
            let current = keeps.iter().position(|keep| keep.table_id() == table_id);
            let winner = match (current, &stale) {
                (Some(idx), Some(stale)) if keeps[idx].same_custody(stale) => {
                    // A handle built later must not adopt the retired slot too.
                    links.slots.retain(|slot| !slot.locates(stale));
                    released.push(core::mem::replace(&mut keeps[idx], fresh.clone()));
                    None
                }
                (Some(idx), _) => Some(keeps[idx].clone()),
                (None, _) => {
                    keeps.push(fresh.clone());
                    None
                }
            };
            match winner {
                Some(winner) => {
                    released.push(fresh);
                    winner
                }
                None => {
                    links.slots.retain(|slot| !slot.is_dead());
                    links.slots.push(fresh.downgrade());
                    fresh
                }
            }
        };
        drop(released);
        drop(stale);
        published
    }

    /// Inserts a new slot for this resource into `table` and returns its first custody.
    fn alloc_in_shared_cold_table(&self, table: &SharedColdResourceTable) -> ColdRef {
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
}

impl<T: ResourceState> fmt::Debug for CoreResource<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.inner.inner_ref();
        let mut state = f.debug_struct("CoreResource");
        state
            .field("type", &inner.type_name)
            .field("label", &inner.resource_label);
        // Omit the field rather than block on the value lock a typed access
        // (including this callback's caller) may hold.
        if let Some(closed) = inner.try_is_closed() {
            state.field("closed", &closed);
        }
        state.field("strong_count", &self.strong_count()).finish()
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

impl<T: ResourceState> WeakCoreResourceBacking<T> {
    fn upgrade(&self) -> Option<CoreResourceBacking<T>> {
        Some(match self {
            Self::Local(weak) => CoreResourceBacking::Local(weak.upgrade()?),
            Self::Reborrowed {
                erased,
                stored_layout,
                reborrow,
            } => CoreResourceBacking::Reborrowed {
                erased: erased.upgrade()?,
                stored_layout: *stored_layout,
                reborrow: *reborrow,
            },
        })
    }

    fn may_fire_owner_down(&self, seq: u64) -> bool {
        self.upgrade()
            .is_some_and(|backing| backing.inner_ref().may_fire_owner_down(seq))
    }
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
    /// Attempt to upgrade to a strong [`CoreResource<T>`] while the resource
    /// lives: while a strong handle exists, or while a BEAM term in a
    /// [`SharedColdResourceTable`] holds it. An allocation that only awaits its
    /// finalizer does not upgrade.
    #[must_use]
    pub fn upgrade(&self) -> Option<CoreResource<T>> {
        let inner = self.inner.upgrade()?;
        let hold = CoreResource::join_or_adopt(&inner, Voucher::Weak)?;
        Some(CoreResource { inner, hold })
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
        let mut state = f.debug_struct("ColdResourceArc");
        state.field("handle", &self.handle());
        // Omit the field rather than block on the value lock a typed access
        // may hold.
        if let Some(closed) = self.inner_ref().try_is_closed() {
            state.field("closed", &closed);
        }
        state.finish()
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
        CoreResource::attach(inner)
    }

    /// Borrow `&T` under the resource's lock.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`] or [`ResourceError::Poisoned`].
    pub fn with_value<R>(&self, f: impl FnOnce(&T) -> R) -> Result<R, ResourceError> {
        let inner = self.inner_ref();
        if inner.poisoned.load(Ordering::Acquire) {
            return Err(ResourceError::Poisoned);
        }
        let guard = inner.value.lock().map_err(|_| ResourceError::Poisoned)?;
        if inner.poisoned.load(Ordering::Acquire) {
            return Err(ResourceError::Poisoned);
        }
        match guard.as_ref() {
            Some(v) => Ok(f(v)),
            None => Err(ResourceError::AlreadyClosed),
        }
    }
}

impl<T: NifResource> CoreResource<T> {
    /// Construct a counted [`CoreResource<T>`] registered in `resource_info_all`
    /// / `resource_info_one`. When [`CoreResourceOwner::current`] exists,
    /// this attempts to bind process ownership and any `on_owner_down` hook.
    /// The resource is still returned if binding fails. Use [`Self::new_owned`]
    /// to choose an owner explicitly and handle binding errors.
    #[must_use]
    pub fn new(value: T) -> Self {
        let res = Self::new_counted(value);
        if let Some(owner) = CoreResourceOwner::current() {
            let _ = res.track_auto_owner(&owner);
        }
        res
    }

    fn new_counted(value: T) -> Self {
        Self::attach(CoreResourceBacking::Local(Arc::new(
            CoreResourceInner::new_counted(
                value,
                T::RESOURCE_NAME,
                T::LAYOUT_HASH,
                T::live_count(),
                T::leaked_destructors(),
            ),
        )))
    }

    fn track_auto_owner(&self, owner: &CoreResourceOwner) -> Result<(), ResourceOwnerError> {
        self.inner.inner_ref().bind_owner(owner, |seq| {
            Arc::new(AutoNifOwnerHook {
                target: self.inner.downgrade(),
                seq,
            })
        })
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
        let resource = Self::new_counted(value);
        resource.track_owner(owner)?;
        Ok(resource)
    }

    /// Bind or re-bind owner-down cleanup to `owner`.
    ///
    /// Tracking an already-closed resource is a no-op. On an error the previous
    /// owner stays bound. If the previous or the new owner exits while the
    /// re-bind is in progress, the hook runs once for that exit and the
    /// resource ends up with no owner. A previous owner that [`Self::new`]
    /// bound for a type without `#[resource(on_owner_down = ...)]` has no hook
    /// to run, but its exit ends the re-bind all the same.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceOwnerError::VmStopped`] or
    /// [`ResourceOwnerError::OwnerExited`].
    pub fn track_owner(&self, owner: &CoreResourceOwner) -> Result<(), ResourceOwnerError> {
        self.inner.inner_ref().bind_owner(owner, |seq| {
            Arc::new(ExplicitOwnerHook {
                target: self.inner.downgrade(),
                seq,
            })
        })
    }
}

impl<T: ResourceState> CoreResource<T> {
    /// Construct an unregistered internal resource handle without live-count
    /// registration.
    #[must_use]
    pub fn new_unregistered(value: T) -> Self {
        Self::attach(CoreResourceBacking::Local(Arc::new(
            CoreResourceInner::new_unregistered(value),
        )))
    }

    /// Downgrade to a non-owning [`WeakCoreResource<T>`].
    #[must_use]
    pub fn downgrade(&self) -> WeakCoreResource<T> {
        WeakCoreResource {
            inner: self.inner.downgrade(),
        }
    }

    /// Return the strong reference count on the resource's underlying
    /// allocation: [`CoreResource`] clones, [`ColdResourceArc`] keeps, live
    /// [`ColdResourceTable`] slots, and transient holders such as an
    /// in-flight lookup or decode all count.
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
    /// `catch_unwind`. Surviving handles observe [`ResourceError::AlreadyClosed`],
    /// or [`ResourceError::Poisoned`] when a panic poisoned the value lock
    /// before the close.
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
        let inner = self.inner.inner_ref();
        if inner.poisoned.load(Ordering::Acquire) {
            return Err(ResourceError::Poisoned);
        }
        let guard = inner.value.lock().map_err(|_| ResourceError::Poisoned)?;
        if inner.poisoned.load(Ordering::Acquire) {
            return Err(ResourceError::Poisoned);
        }
        match guard.as_ref() {
            Some(value) => Ok(f(value)),
            None => Err(ResourceError::AlreadyClosed),
        }
    }

    /// Borrow `&mut T` under the internal mutex.
    ///
    /// If `f` panics while holding `&mut T`, the resource transitions immediately
    /// to poisoned/force-closed (`ResourceError::Poisoned`) and drops the torn state
    /// inside [`CaughtDispatch`] without ever serving torn state to later callers.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`] if closed, or
    /// [`ResourceError::Poisoned`] if a prior holder panicked.
    pub fn with_value_mut<F, R>(&self, f: F) -> Result<R, ResourceError>
    where
        F: FnOnce(&mut T) -> R,
    {
        let inner = self.inner.inner_ref();
        if inner.poisoned.load(Ordering::Acquire) {
            return Err(ResourceError::Poisoned);
        }
        let mut guard = inner.value.lock().map_err(|_| ResourceError::Poisoned)?;
        if inner.poisoned.load(Ordering::Acquire) {
            return Err(ResourceError::Poisoned);
        }
        let Some(value) = guard.as_mut() else {
            return Err(ResourceError::AlreadyClosed);
        };
        match catch_unwind(AssertUnwindSafe(|| f(value))) {
            Ok(out) => Ok(out),
            Err(panic_payload) => {
                let torn = guard.take();
                inner.poisoned.store(true, Ordering::Release);
                drop(guard);
                inner.close_owner_tracking();
                drop_caught_with_dispatch(torn, inner.leaked_count, inner.type_name);
                std::panic::resume_unwind(panic_payload);
            }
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

    /// Allocate a slot in `table` and write its 2-word `HDR_COLD_HANDLE` boxed
    /// representation (`[header(Resource, generation), slot_idx]`) into `heap`.
    ///
    /// The heap words are an untracked coordinate: they acquire no table
    /// custody, and the slot's lifetime is owned by the table, not by any one
    /// heap word.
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
        erased_keep: &HeapResourceArc<dyn Any + Send + Sync + 'static>,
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

    fn lookup_error(error: ColdResourceLookupError) -> ResourceError {
        match error {
            ColdResourceLookupError::MissingOrRetired => ResourceError::AlreadyClosed,
            ColdResourceLookupError::StaleDevResource {
                type_name,
                old_gen,
                new_gen,
            } => ResourceError::StaleDevResource {
                type_name,
                old_gen,
                new_gen,
            },
            ColdResourceLookupError::TypeMismatch { found, .. } => ResourceError::TypeMismatch {
                expected: std::any::type_name::<T>(),
                actual: if found.is_empty() {
                    "<mismatched cold resource>"
                } else {
                    found
                },
            },
        }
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
                Self::resolve_erased_keep(&erased_keep, stored, expected)
            });
        match res {
            Ok(inner) => Ok(Self::attach(inner)),
            Err(error) => Err(Self::lookup_error(error)),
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
            Err(error) => Err(Self::lookup_error(error)),
        }
    }

    /// Recover a [`CoreResource<T>`] from a [`SharedColdResourceTable`].
    ///
    /// # Errors
    ///
    /// The same errors as [`Self::from_cold_table`]:
    /// [`ResourceError::AlreadyClosed`], [`ResourceError::StaleDevResource`], or
    /// [`ResourceError::TypeMismatch`].
    pub fn from_shared_cold_table(
        table: &SharedColdResourceTable,
        id: ColdHandleId,
    ) -> Result<Self, ResourceError> {
        if id.kind != ColdKind::Resource {
            return Err(ResourceError::AlreadyClosed);
        }
        let expected = Self::expected_dev_layout();
        // The looked-up custody stays in hand until `attach` has adopted the slot.
        let res = table
            .get_erased_resource_arc_checked_layout(id.slot_idx, id.generation, expected)
            .and_then(|(custody, stored)| {
                Self::resolve_erased_keep(&custody, stored, expected).map(|inner| (inner, custody))
            });
        match res {
            Ok((inner, custody)) => {
                let resource = Self::attach(inner);
                drop(custody);
                Ok(resource)
            }
            Err(error) => Err(Self::lookup_error(error)),
        }
    }

    /// Borrows a linked SDK resource's value while its table slot is locked.
    /// A busy, closed or poisoned value is unavailable to the callback.
    #[doc(hidden)]
    pub fn try_with_shared_value<R>(
        table: &SharedColdResourceTable,
        id: ColdHandleId,
        f: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        table.with_resource_checked_layout(
            id,
            Self::expected_dev_layout(),
            |inner: &CoreResourceInner<T>| {
                let guard = inner.value.try_lock().ok()?;
                if inner.poisoned.load(Ordering::Acquire) {
                    return None;
                }
                guard.as_ref().map(f)
            },
        )?
    }

    /// Decode a 2-word `HDR_COLD_HANDLE` word from `heap` and resolve it in `table`.
    ///
    /// # Errors
    ///
    /// - [`ResourceError::AlreadyClosed`] if the slot was retired, `id.kind` is
    ///   not [`ColdKind::Resource`], or the word does not decode to a handle.
    /// - [`ResourceError::StaleDevResource`] if the handle belongs to an older
    ///   `dreamvm dev` `cdylib` generation whose layout hash changed.
    /// - [`ResourceError::TypeMismatch`] if the live slot holds a different type.
    ///
    /// The same errors apply to [`Self::from_cold_table`], which the decode
    /// forwards to.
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
    /// The same errors as [`Self::from_heap_word`]: [`ResourceError::AlreadyClosed`],
    /// [`ResourceError::StaleDevResource`], or [`ResourceError::TypeMismatch`].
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

/// Non-generic release-codegen inspection probe: resolves a `CoreResource<u64>`
/// slot in `ColdResourceTable` and reads its `u64` value. Inspect the emitted
/// assembly for a given target and toolchain (for example under `--emit=asm`)
/// to check for `sret` spills and panic bounds-check calls; this signature
/// alone establishes no instruction-level outcome.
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

    thread_local! {
        static BEFORE_COMMIT: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    /// `bind_owner` calls this once the registry can see the new hook and
    /// before the rebind commits.
    pub(super) fn run_before_commit() {
        if let Some(step) = BEFORE_COMMIT.take() {
            step();
        }
    }

    struct Probe;

    static PROBE_COUNT: AtomicUsize = AtomicUsize::new(0);

    impl NifResource for Probe {
        const RESOURCE_NAME: &'static str = "core_resource_owner_leak_probe";

        fn live_count() -> &'static AtomicUsize {
            &PROBE_COUNT
        }
    }

    impl CoreOnOwnerDown for Probe {
        fn on_owner_down(&self, _owner: ErlyPid) {}
    }

    fn tracked(registry: &CoreResourceOwnerRegistry) -> (usize, usize) {
        let leases = registry.leases.lock().unwrap().live.len();
        let buckets = registry.buckets.lock().unwrap().by_owner.len();
        (leases, buckets)
    }

    #[test]
    fn debug_formatting_inside_typed_access_omits_the_contended_field() {
        let resource = CoreResource::new_unregistered(1_u64);
        resource
            .with_value(|_| {
                // This callback holds the value lock. Debug must not read the
                // closed state through that lock: it omits the field instead
                // of deadlocking on the same-thread holder.
                let rendered = format!("{resource:?}");
                assert!(rendered.contains("CoreResource"), "got: {rendered}");
                assert!(!rendered.contains("closed"), "got: {rendered}");
            })
            .expect("open");
        // Uncontended formatting keeps the closed field.
        assert!(
            format!("{resource:?}").contains("closed"),
            "got: {:?}",
            resource
        );
    }

    /// A poisoned value lock must format as `closed: true` in both Debug
    /// formatters: blocking access reports a poisoned resource closed, so the
    /// lock-free read must agree instead of omitting the field. Only an
    /// actively contended lock omits it.
    #[test]
    fn debug_formatting_reports_a_poisoned_resource_as_closed() {
        let resource = CoreResource::new_unregistered(1_u64);
        let panicker = {
            let resource = resource.clone();
            std::thread::spawn(move || {
                let _ = resource.with_value(|_| panic!("poison the value lock"));
            })
        };
        let _ = panicker.join();
        assert!(resource.is_closed(), "poison reads as closed");

        let rendered = format!("{resource:?}");
        assert!(
            rendered.contains("closed: true"),
            "CoreResource Debug must report a poisoned resource closed: {rendered}"
        );

        let mut table = ColdResourceTable::new();
        let id = resource.alloc_in_cold_table(&mut table);
        let cold = CoreResource::<u64>::get_keep_from_cold_table(&table, id).expect("keep guard");
        let cold_rendered = format!("{cold:?}");
        assert!(
            cold_rendered.contains("closed: true"),
            "ColdResourceArc Debug must report a poisoned resource closed: {cold_rendered}"
        );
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

    #[test]
    fn owner_down_and_held_resources_do_not_deadlock_when_liveness_drops_resource() {
        struct DropOnLivenessHook {
            held: Mutex<Option<CoreResource<Probe>>>,
        }

        impl ErasedCoreOwnerDownHook for DropOnLivenessHook {
            fn resource_label(&self) -> &'static str {
                "drop_on_liveness"
            }

            fn is_live_open(&self) -> bool {
                // Dropping the final `CoreResource` runs `CoreResourceInner::drop`,
                // which re-enters `CoreResourceOwnerRegistry::unregister_hook`.
                drop(self.held.lock().unwrap().take());
                false
            }

            fn fire_owner_down(&self, _owner: ErlyPid, _reason: Option<&str>) {}
        }

        let run_with_timeout = |f: Box<dyn FnOnce() + Send>| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                f();
                let _ = tx.send(());
            });
            rx.recv_timeout(std::time::Duration::from_secs(2))
                .expect("registry operation must not deadlock when liveness drops a resource");
        };

        run_with_timeout(Box::new(|| {
            let registry = Arc::new(CoreResourceOwnerRegistry::new());
            let pid = CorePid::new(777, 1);
            let owner = registry.owner_for(pid);
            let res = CoreResource::new_owned(Probe, &owner).expect("live owner");
            let hook: Arc<dyn ErasedCoreOwnerDownHook> = Arc::new(DropOnLivenessHook {
                held: Mutex::new(Some(res)),
            });
            let _reg = registry
                .register_hook(&owner, hook)
                .expect("register test hook");
            let _ = registry.fire_owner_down(pid);
        }));

        run_with_timeout(Box::new(|| {
            let registry = Arc::new(CoreResourceOwnerRegistry::new());
            let pid = CorePid::new(778, 1);
            let owner = registry.owner_for(pid);
            let res = CoreResource::new_owned(Probe, &owner).expect("live owner");
            let hook: Arc<dyn ErasedCoreOwnerDownHook> = Arc::new(DropOnLivenessHook {
                held: Mutex::new(Some(res)),
            });
            let _reg = registry
                .register_hook(&owner, hook)
                .expect("register test hook");
            let _ = registry.held_resources_for(pid);
        }));
    }

    #[test]
    fn owner_down_and_to_erly_pid_preserve_scheduler_home_in_serial() {
        struct CapturePid(Mutex<Option<ErlyPid>>);

        static CAPTURE_COUNT: AtomicUsize = AtomicUsize::new(0);

        impl NifResource for CapturePid {
            const RESOURCE_NAME: &'static str = "capture_pid_probe";

            fn live_count() -> &'static AtomicUsize {
                &CAPTURE_COUNT
            }
        }

        impl CoreOnOwnerDown for CapturePid {
            fn on_owner_down(&self, owner: ErlyPid) {
                *self.0.lock().unwrap() = Some(owner);
            }
        }

        let raw = RawWord::local_pid(5, 19, 4242);
        let core_pid = CorePid::from_raw(raw).expect("valid local pid");
        let expected_serial = core_pid.parts().packed_serial();
        assert_ne!(expected_serial, u32::from(core_pid.generation()));

        let default_node = NodeName::from_atom(erly_symbols::Atom::from_static("nonode@nohost"))
            .expect("valid node name");
        let converted = core_pid.to_erly_pid(default_node, 0);
        let canonical = dreamvm_core_word::erly_bridge::local_raw_word_to_erly_pid(
            raw,
            &erly_symbols::Atom::from_static("nonode@nohost"),
            0,
        )
        .expect("canonical conversion");
        assert_eq!(converted, canonical);
        assert_eq!(converted.serial(), expected_serial);

        // Default node branch in `CoreResourceOwnerRegistry::resolve_erly_pid`.
        let registry = Arc::new(CoreResourceOwnerRegistry::new());
        let owner = registry.owner_for(core_pid);
        let res = CoreResource::new_owned(CapturePid(Mutex::new(None)), &owner).expect("owned");
        assert_eq!(registry.fire_owner_down(core_pid), 1);
        let observed = res
            .with_value(|c| c.0.lock().unwrap().clone())
            .expect("open")
            .expect("callback fired");
        assert_eq!(observed, canonical);

        // Custom node branch in `CoreResourceOwnerRegistry::resolve_erly_pid`.
        let custom_node = erly_symbols::Atom::from_static("node@example");
        let registry_custom = Arc::new(CoreResourceOwnerRegistry::new());
        registry_custom.set_node_identity(custom_node.clone(), 9);
        let owner_custom = registry_custom.owner_for(core_pid);
        let res_custom =
            CoreResource::new_owned(CapturePid(Mutex::new(None)), &owner_custom).expect("owned");
        assert_eq!(registry_custom.fire_owner_down(core_pid), 1);
        let observed_custom = res_custom
            .with_value(|c| c.0.lock().unwrap().clone())
            .expect("open")
            .expect("callback fired");
        let canonical_custom =
            dreamvm_core_word::erly_bridge::local_raw_word_to_erly_pid(raw, &custom_node, 9)
                .expect("canonical custom conversion");
        assert_eq!(observed_custom, canonical_custom);
        assert_eq!(observed_custom.serial(), expected_serial);
    }

    /// Racing identity writers settle on the identity the table holds, and no
    /// pid owner-down could deliver ever names a node of one writer with the
    /// creation of another.
    ///
    /// Each round starts both writers together and, once they finish, checks
    /// that the delivered identity is the last one the table recorded. A
    /// delivery path that tracked the identity in a second, separately
    /// updated place would disagree with the table in some round; checking
    /// every round makes that disagreement near-certain instead of leaving it
    /// to one final interleaving. Meanwhile an observer checks every
    /// delivery against the identities writers publish.
    #[test]
    fn racing_identity_writers_settle_on_the_recorded_identity() {
        use std::sync::Barrier;

        let pid = CorePid::from_raw(RawWord::local_pid(5, 19, 4242)).expect("valid local pid");
        let identities = [
            (erly_symbols::Atom::from_static("node@example"), 9_u32),
            (erly_symbols::Atom::from_static("nonode@nohost"), 0),
        ];
        let registry = Arc::new(CoreResourceOwnerRegistry::new());
        let done = Arc::new(AtomicBool::new(false));

        /// Stops and joins the observer however the test ends, so a failed
        /// round never leaves it spinning.
        struct Observer(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);
        impl Drop for Observer {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
                if let Some(thread) = self.1.take() {
                    // A panic already in flight reports the first failure.
                    let joined = thread.join();
                    if !std::thread::panicking() {
                        joined.expect("observer saw only whole identities");
                    }
                }
            }
        }
        let observer = {
            let (registry, done) = (Arc::clone(&registry), Arc::clone(&done));
            let identities = identities.clone();
            Observer(
                Arc::clone(&done),
                Some(std::thread::spawn(move || {
                    while !done.load(Ordering::Acquire) {
                        let seen = registry.resolve_erly_pid(pid);
                        let identity = (seen.node().clone(), seen.creation());
                        assert!(
                            identities.contains(&identity),
                            "observed a mixed identity: {identity:?}"
                        );
                    }
                })),
            )
        };

        for round in 0..2_000 {
            let start = Barrier::new(identities.len());
            std::thread::scope(|scope| {
                for (node, creation) in &identities {
                    let (registry, start) = (&registry, &start);
                    scope.spawn(move || {
                        start.wait();
                        registry.set_node_identity(node.clone(), *creation);
                    });
                }
            });

            let recorded = registry.node_identity.read().expect("identity").clone();
            let delivered = registry.resolve_erly_pid(pid);
            assert_eq!(
                (delivered.node().clone(), delivered.creation()),
                recorded,
                "round {round}: delivery must follow the recorded identity"
            );
        }
        drop(observer);
    }

    /// Owner binding, close, and owner-down sweeps racing on one resource.
    mod owner_claims {
        use super::*;
        use std::sync::Barrier;

        static TRACKED_COUNT: AtomicUsize = AtomicUsize::new(0);

        #[derive(Clone, Default)]
        struct Counts {
            /// The local id of each owner the hook ran for.
            downs: Arc<Mutex<Vec<u32>>>,
            drops: Arc<AtomicUsize>,
        }

        impl Counts {
            fn get(&self) -> (usize, usize) {
                (
                    self.downs.lock().unwrap().len(),
                    self.drops.load(Ordering::SeqCst),
                )
            }
        }

        struct Tracked {
            counts: Counts,
            /// Dropped by the owner-down hook.
            held: Arc<Mutex<Option<CoreResource<Tracked>>>>,
        }

        impl Tracked {
            fn new(counts: &Counts) -> Self {
                Self {
                    counts: counts.clone(),
                    held: Arc::default(),
                }
            }
        }

        impl Drop for Tracked {
            fn drop(&mut self) {
                self.counts.drops.fetch_add(1, Ordering::SeqCst);
            }
        }

        impl NifResource for Tracked {
            const RESOURCE_NAME: &'static str = "owner_claims_tracked";

            fn live_count() -> &'static AtomicUsize {
                &TRACKED_COUNT
            }
        }

        impl CoreOnOwnerDown for Tracked {
            fn on_owner_down(&self, owner: ErlyPid) {
                let held = self.held.lock().unwrap().take();
                drop(held);
                assert_eq!(
                    self.counts.drops.load(Ordering::SeqCst),
                    0,
                    "the value outlives its own hook"
                );
                self.counts.downs.lock().unwrap().push(owner.id());
            }
        }

        fn registry() -> Arc<CoreResourceOwnerRegistry> {
            Arc::new(CoreResourceOwnerRegistry::new())
        }

        fn pid(id: u32) -> CorePid {
            CorePid::new(id, 1)
        }

        /// A second handle to `resource` as another dev `cdylib` generation sees it.
        fn reborrowed(resource: &CoreResource<Tracked>) -> CoreResource<Tracked> {
            CoreResource::attach(CoreResourceBacking::Reborrowed {
                erased: resource.inner.erased_arc(),
                stored_layout: resource.inner.inner_ref().layout,
                reborrow: |any, _| any.downcast_ref::<CoreResourceInner<Tracked>>(),
            })
        }

        /// Binds `resource` to `owner` and sweeps `exiting`, each on its own
        /// thread, after the registry sees the new hook and before the rebind
        /// commits. The rebind must lose to them.
        ///
        /// The sweeps finish while `bind_owner` holds `owner_registration`, so
        /// this also shows that they do not need that lock.
        fn rebind_losing_to_exits<const N: usize>(
            resource: &CoreResource<Tracked>,
            registry: &Arc<CoreResourceOwnerRegistry>,
            owner: CorePid,
            exiting: [CorePid; N],
        ) {
            let ran = Arc::new(AtomicBool::new(false));
            BEFORE_COMMIT.set(Some(Box::new({
                let (registry, ran) = (Arc::clone(registry), Arc::clone(&ran));
                move || {
                    let (done, finished) = std::sync::mpsc::channel();
                    let start = Arc::new(Barrier::new(N));
                    for pid in exiting {
                        let (registry, start) = (Arc::clone(&registry), Arc::clone(&start));
                        let done = done.clone();
                        std::thread::spawn(move || {
                            start.wait();
                            registry.fire_owner_down(pid);
                            let _ = done.send(());
                        });
                    }
                    for _ in exiting {
                        finished
                            .recv_timeout(std::time::Duration::from_secs(10))
                            .expect("a sweep does not wait for the rebind");
                    }
                    ran.store(true, Ordering::SeqCst);
                }
            })));
            resource.track_owner(&registry.owner_for(owner)).unwrap();
            assert!(ran.load(Ordering::SeqCst));
            let inner = resource.inner.inner_ref();
            assert!(lock_unpoisoned(&inner.owner_registration).is_none());
            assert_eq!(registry.fire_owner_down(owner), 0);
        }

        #[test]
        fn a_sweep_between_insert_and_commit_fires_the_new_hook_once() {
            let (registry, counts) = (registry(), Counts::default());
            let resource = CoreResource::new(Tracked::new(&counts));
            rebind_losing_to_exits(&resource, &registry, pid(1), [pid(1)]);
            assert_eq!(*counts.downs.lock().unwrap(), [1]);
        }

        #[test]
        fn the_previous_owners_sweep_during_a_rebind_spends_the_only_claim() {
            let (registry, counts) = (registry(), Counts::default());
            let resource =
                CoreResource::new_owned(Tracked::new(&counts), &registry.owner_for(pid(1)))
                    .unwrap();
            rebind_losing_to_exits(&resource, &registry, pid(2), [pid(1)]);
            assert_eq!(*counts.downs.lock().unwrap(), [1]);
        }

        #[test]
        fn both_owners_exiting_during_a_rebind_have_one_winner() {
            for _ in 0..50 {
                let (registry, counts) = (registry(), Counts::default());
                let resource =
                    CoreResource::new_owned(Tracked::new(&counts), &registry.owner_for(pid(1)))
                        .unwrap();
                rebind_losing_to_exits(&resource, &registry, pid(2), [pid(1), pid(2)]);
                assert_eq!(counts.get(), (1, 0));
            }
        }

        /// `Tracked` has no `#[resource(on_owner_down = ...)]`, so its ambient
        /// registration only tracks the owner.
        #[test]
        fn a_tracking_only_owners_exit_during_a_rebind_ends_it_without_a_callback() {
            const { assert!(!Tracked::HAS_OWNER_DOWN) };
            let (registry, counts) = (registry(), Counts::default());
            let resource = with_core_resource_owner(registry.owner_for(pid(1)), || {
                CoreResource::new(Tracked::new(&counts))
            });
            assert_eq!(registry.held_resources_for(pid(1)).len(), 1);
            rebind_losing_to_exits(&resource, &registry, pid(2), [pid(1)]);
            assert_eq!(counts.get(), (0, 0));
        }

        #[test]
        fn a_rebind_moves_the_hook_and_a_failed_one_leaves_it() {
            let (registry, counts) = (registry(), Counts::default());
            let resource =
                CoreResource::new_owned(Tracked::new(&counts), &registry.owner_for(pid(1)))
                    .unwrap();
            resource.track_owner(&registry.owner_for(pid(2))).unwrap();
            assert_eq!(registry.fire_owner_down(pid(1)), 0);
            assert_eq!(
                resource.track_owner(&registry.owner_for(pid(1))),
                Err(ResourceOwnerError::OwnerExited)
            );
            assert_eq!(registry.fire_owner_down(pid(2)), 1);
            assert_eq!(counts.get(), (1, 0));
            // A resource whose hook ran can be bound again.
            resource.track_owner(&registry.owner_for(pid(3))).unwrap();
            assert_eq!(registry.fire_owner_down(pid(3)), 1);
            assert_eq!(counts.get(), (2, 0));
        }

        #[test]
        fn rebinding_and_listing_do_not_wait_for_a_value_callback() {
            let (registry, counts) = (registry(), Counts::default());
            let resource = CoreResource::new(Tracked::new(&counts));
            let (done, finished) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let held = resource.with_value(|_| {
                    resource.track_owner(&registry.owner_for(pid(1))).unwrap();
                    registry.held_resources_for(pid(1))
                });
                let _ = done.send(held);
            });
            assert_eq!(
                finished
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .expect("no deadlock on the value lock"),
                Ok(vec![(Tracked::RESOURCE_NAME, 1)])
            );
        }

        #[test]
        fn a_reborrowed_handle_tracks_its_owner_and_is_pinned_by_the_hook() {
            let (registry, counts) = (registry(), Counts::default());
            let local = CoreResource::new(Tracked::new(&counts));
            let handle = reborrowed(&local);
            handle.track_owner(&registry.owner_for(pid(1))).unwrap();
            assert_eq!(
                registry.held_resources_for(pid(1)),
                [(Tracked::RESOURCE_NAME, 1)]
            );
            // The hook drops the last handle while it runs.
            let held = local.with_value(|value| Arc::clone(&value.held)).unwrap();
            drop(local);
            *held.lock().unwrap() = Some(handle);
            assert_eq!(registry.fire_owner_down(pid(1)), 1);
            assert_eq!(counts.get(), (1, 1));
        }

        #[test]
        fn racing_rebinds_closes_and_sweeps_fire_once_per_owner_and_drop_once() {
            const ROUNDS: usize = 2_000;
            let (done, finished) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let start = Barrier::new(4);
                let rounds: Vec<_> = (0..ROUNDS)
                    .map(|round| {
                        let (registry, counts) = (registry(), Counts::default());
                        let owners = [1, 2].map(|id| registry.owner_for(pid(id)));
                        let resource =
                            CoreResource::new_owned(Tracked::new(&counts), &owners[0]).unwrap();
                        // Odd rounds race through a reborrowed handle.
                        let racing = if round % 2 == 1 {
                            reborrowed(&resource)
                        } else {
                            resource.clone()
                        };
                        (registry, counts, owners, resource, racing)
                    })
                    .collect();
                std::thread::scope(|scope| {
                    let each = |act: fn(
                        &CoreResourceOwnerRegistry,
                        &[CoreResourceOwner; 2],
                        &CoreResource<Tracked>,
                    )| {
                        let (start, rounds) = (&start, &rounds);
                        scope.spawn(move || {
                            for (registry, _, owners, _, racing) in rounds {
                                start.wait();
                                act(registry, owners, racing);
                            }
                        });
                    };
                    each(|_, owners, racing| {
                        let _ = racing.track_owner(&owners[1]);
                    });
                    each(|_, _, racing| racing.close());
                    each(|registry, _, _| {
                        registry.fire_owner_down(pid(1));
                    });
                    each(|registry, _, _| {
                        registry.fire_owner_down(pid(2));
                    });
                });
                for (registry, counts, _, _, _) in &rounds {
                    // Both owners may fire: the rebind can follow the first sweep.
                    let mut downs = counts.downs.lock().unwrap().clone();
                    downs.sort_unstable();
                    assert!(
                        matches!(downs[..], [] | [1] | [2] | [1, 2]),
                        "ran for {downs:?}"
                    );
                    assert_eq!(counts.drops.load(Ordering::SeqCst), 1);
                    assert_eq!(tracked(registry), (0, 0));
                }
                let _ = done.send(());
            });
            finished
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("every round finishes without a deadlock or failed check");
        }

        #[test]
        fn owners_minted_after_exit_or_stop_are_revoked_and_untracked() {
            let (registry, counts) = (registry(), Counts::default());
            registry.fire_owner_down(pid(1));
            assert_eq!(
                CoreResource::new_owned(Tracked::new(&counts), &registry.owner_for(pid(1)))
                    .unwrap_err(),
                ResourceOwnerError::OwnerExited
            );
            assert_eq!(tracked(&registry), (0, 0));

            registry.stop_vm();
            let stopped = registry.owner_for(pid(2));
            assert!(!stopped.lease.alive.load(Ordering::Acquire));
            assert_eq!(
                CoreResource::new_owned(Tracked::new(&counts), &stopped).unwrap_err(),
                ResourceOwnerError::VmStopped
            );
            assert_eq!(tracked(&registry), (0, 0));
        }

        /// Generations run `1..=16383`, then start over at 1.
        const PID_GENERATIONS: u16 = 0x3FFF;

        fn slot(generation: u16) -> CorePid {
            CorePid::new(7, generation)
        }

        fn mints_live(registry: &Arc<CoreResourceOwnerRegistry>, pid: CorePid) -> bool {
            registry.owner_for(pid).lease.alive.load(Ordering::Acquire)
        }

        /// A registry whose liveness hook reports only the returned pid alive,
        /// as a process table does for one slot.
        fn registry_with_hook() -> (Arc<CoreResourceOwnerRegistry>, Arc<AtomicU64>) {
            let (registry, current) = (registry(), Arc::new(AtomicU64::new(0)));
            registry.set_pid_liveness_hook(Some(Arc::new({
                let current = Arc::clone(&current);
                move |pid| current.load(Ordering::SeqCst) == pid.0
            })));
            (registry, current)
        }

        #[test]
        fn a_reused_process_slot_is_live_again_and_keeps_one_exit_record() {
            let (hooked, current) = registry_with_hook();
            for registry in [registry(), hooked] {
                for generation in (1..=PID_GENERATIONS).chain(1..=3) {
                    current.store(slot(generation).raw().0, Ordering::SeqCst);
                    assert!(mints_live(&registry, slot(generation)), "{generation}");
                    // The sweep runs before the process table frees the slot.
                    registry.fire_owner_down(slot(generation));
                    assert!(!mints_live(&registry, slot(generation)), "{generation}");
                }
                // A late second sweep of earlier processes revives no later one.
                registry.fire_owner_down(slot(PID_GENERATIONS));
                registry.fire_owner_down(slot(1));
                assert!(!mints_live(&registry, slot(PID_GENERATIONS)));
                assert!(!mints_live(&registry, slot(3)));
                current.store(slot(4).raw().0, Ordering::SeqCst);
                assert!(mints_live(&registry, slot(4)));
                // Another scheduler's slot with the same index is unrelated.
                let elsewhere = CorePid::with_sched_home(1, 7, 3);
                current.store(elsewhere.raw().0, Ordering::SeqCst);
                assert!(mints_live(&registry, elsewhere));
                assert_eq!(lock_unpoisoned(&registry.leases).exited.len(), 1);
            }
        }

        #[test]
        fn generations_released_without_a_sweep_do_not_look_exited() {
            let (hooked, current) = registry_with_hook();
            for registry in [registry(), hooked] {
                for (swept, live) in [
                    (1, 8_194),
                    (8_194, PID_GENERATIONS),
                    (PID_GENERATIONS, 8_191),
                    (8_191, 2),
                ] {
                    registry.fire_owner_down(slot(swept));
                    current.store(slot(live).raw().0, Ordering::SeqCst);
                    assert!(mints_live(&registry, slot(live)), "{swept} then {live}");
                    assert!(!mints_live(&registry, slot(swept)));
                }
            }
        }

        #[test]
        fn the_liveness_hook_refuses_a_pid_whose_exit_is_no_longer_recorded() {
            let (registry, current) = registry_with_hook();
            for generation in 1..=8_192 {
                registry.fire_owner_down(slot(generation));
            }
            current.store(slot(8_193).raw().0, Ordering::SeqCst);
            let stale = registry.owner_for(slot(1));
            let counts = Counts::default();
            assert_eq!(
                CoreResource::new_owned(Tracked::new(&counts), &stale).unwrap_err(),
                ResourceOwnerError::OwnerExited
            );
            assert_eq!(tracked(&registry), (0, 0));
            assert!(mints_live(&registry, slot(8_193)));
        }

        #[test]
        fn the_liveness_hook_may_call_back_into_the_registry() {
            let registry = registry();
            let reentrant = Arc::downgrade(&registry);
            registry.set_pid_liveness_hook(Some(Arc::new(move |pid| {
                let registry = reentrant.upgrade().expect("the test holds the registry");
                registry.set_pid_liveness_hook(None);
                registry.fire_owner_down(CorePid::from_raw(pid).expect("a pid"));
                true
            })));
            let (done, finished) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = done.send(mints_live(&registry, pid(1)));
            });
            let live = finished
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the hook runs with no registry lock held");
            assert!(!live, "the exit during the probe revoked the lease");
        }

        #[test]
        fn a_declared_birth_revives_a_pid_that_wrapped_without_other_sweeps() {
            let (hooked, current) = registry_with_hook();
            current.store(slot(1).raw().0, Ordering::SeqCst);
            for registry in [registry(), hooked] {
                registry.fire_owner_down(slot(1));
                assert!(!mints_live(&registry, slot(1)));
                registry.mark_owner_born(slot(1));
                assert!(mints_live(&registry, slot(1)));
                registry.fire_owner_down(slot(1));
                assert!(!mints_live(&registry, slot(1)));
            }
        }

        /// The liveness hook decides its answer, runs the rest of the race,
        /// and only then returns, so the caller acts on a stale "dead".
        #[test]
        fn a_stale_dead_probe_leaves_the_reused_pids_new_lease_alone() {
            type Race = Box<dyn FnOnce() + Send>;
            for joins_unswept_lease in [false, true] {
                let (registry, counts) = (registry(), Counts::default());
                let alive = Arc::new(AtomicBool::new(false));
                let race: Arc<Mutex<Option<Race>>> = Arc::default();
                registry.set_pid_liveness_hook(Some(Arc::new({
                    let (alive, race) = (Arc::clone(&alive), Arc::clone(&race));
                    move |_| {
                        let answer = alive.load(Ordering::SeqCst);
                        let step = race.lock().unwrap().take();
                        if let Some(step) = step {
                            step();
                        }
                        answer
                    }
                })));
                for generation in 1..=5 {
                    registry.fire_owner_down(slot(generation));
                }
                assert!(!lock_unpoisoned(&registry.leases).has_exited(slot(1)));
                let unswept = joins_unswept_lease.then(|| {
                    alive.store(true, Ordering::SeqCst);
                    let owner = registry.owner_for(slot(1));
                    assert!(owner.lease.alive.load(Ordering::Acquire));
                    alive.store(false, Ordering::SeqCst);
                    owner
                });

                let (send, newborn) = std::sync::mpsc::channel();
                *race.lock().unwrap() = Some(Box::new({
                    let (registry, counts) = (Arc::clone(&registry), counts.clone());
                    move || {
                        registry.mark_owner_born(slot(1));
                        alive.store(true, Ordering::SeqCst);
                        let owner = registry.owner_for(slot(1));
                        let first = CoreResource::new_owned(Tracked::new(&counts), &owner)
                            .expect("the new process is alive");
                        send.send((owner, first)).unwrap();
                    }
                }));
                let stale = registry.owner_for(slot(1));
                let (owner, _first) = newborn.try_recv().expect("the race ran");

                for old in unswept.iter().chain([&stale]) {
                    assert_eq!(
                        CoreResource::new_owned(Tracked::new(&Counts::default()), old).unwrap_err(),
                        ResourceOwnerError::OwnerExited
                    );
                }
                let _second = CoreResource::new_owned(Tracked::new(&counts), &owner)
                    .expect("the stale probe did not revoke the new lease");
                assert!(Arc::ptr_eq(
                    &owner.lease,
                    &registry.owner_for(slot(1)).lease
                ));
                assert_eq!(registry.fire_owner_down(slot(1)), 2);
                assert_eq!(counts.get(), (2, 0));
                assert_eq!(tracked(&registry), (0, 0));
            }
        }

        #[test]
        fn an_owner_whose_last_resource_closes_keeps_no_bucket() {
            let (registry, counts) = (registry(), Counts::default());
            let owner = registry.owner_for(pid(1));
            let [first, second] =
                [(); 2].map(|()| CoreResource::new_owned(Tracked::new(&counts), &owner).unwrap());
            first.close();
            assert_eq!(tracked(&registry), (1, 1));
            second.close();
            assert_eq!(tracked(&registry), (1, 0));
            let _third = CoreResource::new_owned(Tracked::new(&counts), &owner).unwrap();
            assert_eq!(tracked(&registry), (1, 1));
        }

        #[test]
        fn a_sweep_revokes_the_lease_before_it_releases_the_lease_lock() {
            let registry = registry();
            let owner = registry.owner_for(pid(1));
            let mut leases = lock_unpoisoned(&registry.leases);
            leases.sweep(pid(1));
            assert!(leases.live.is_empty());
            assert!(!owner.lease.alive.load(Ordering::Acquire));
        }

        #[test]
        fn a_resource_outliving_its_owner_leaves_the_reused_pids_hook_alone() {
            let closes: [fn(CoreResource<Tracked>); 3] = [
                |old| old.close(),
                drop,
                |old| {
                    let elsewhere = registry();
                    old.track_owner(&elsewhere.owner_for(pid(9))).unwrap();
                },
            ];
            for close in closes {
                let (registry, old, new) = (registry(), Counts::default(), Counts::default());
                let own = |counts: &Counts| {
                    CoreResource::new_owned(Tracked::new(counts), &registry.owner_for(slot(1)))
                        .unwrap()
                };
                let old_resource = own(&old);
                for generation in 1..=PID_GENERATIONS {
                    registry.fire_owner_down(slot(generation));
                }
                let _new_resource = own(&new);
                close(old_resource);
                assert_eq!(registry.fire_owner_down(slot(1)), 1);
                assert_eq!((old.get().0, new.get().0), (1, 1));
            }
        }

        #[test]
        fn a_shared_table_lookup_reports_the_mismatched_type() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new(Tracked::new(&Counts::default()));
            let id = resource.shared_cold_ref(&table).id();
            assert_eq!(
                CoreResource::<u64>::from_shared_cold_table(&table, id).unwrap_err(),
                ResourceError::TypeMismatch {
                    expected: "u64",
                    actual: Tracked::RESOURCE_NAME,
                }
            );
        }
    }

    /// Resource term identity: every term for one live object names one slot.
    mod identity {
        use super::*;

        fn decode(table: &SharedColdResourceTable, id: ColdHandleId) -> CoreResource<u64> {
            CoreResource::from_shared_cold_table(table, id).expect("a live slot decodes")
        }

        fn kept_tables(resource: &CoreResource<u64>) -> usize {
            lock_unpoisoned(&resource.hold.keeps).len()
        }

        #[test]
        fn encodes_clones_and_decoded_handles_name_one_slot() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(7_u64);
            let first = resource.shared_cold_ref(&table);
            assert!(resource.shared_cold_ref(&table).same_custody(&first));
            assert!(
                resource
                    .clone()
                    .shared_cold_ref(&table)
                    .same_custody(&first)
            );
            let decoded = decode(&table, first.id());
            assert!(decoded.shared_cold_ref(&table).same_custody(&first));

            let other = CoreResource::new_unregistered(7_u64);
            assert_ne!(other.shared_cold_ref(&table).id(), first.id());
            assert_eq!(table.live_count(), 2);
        }

        #[test]
        fn a_rust_handle_keeps_the_slot_after_every_term_drops() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(1_u64);
            let id = resource.shared_cold_ref(&table).id();
            // No term holds the slot now; serialized bytes still revive it.
            assert!(table.is_live(id));
            let revived = table
                .custody(id)
                .expect("old bytes revive while Rust holds");
            drop(revived);
            assert_eq!(resource.shared_cold_ref(&table).id(), id);

            // A handle decoded from the term reaches the same value.
            let decoded = decode(&table, id);
            decoded.with_value_mut(|v| *v = 41).expect("open");
            assert_eq!(resource.with_value(|v| *v), Ok(41));
        }

        #[test]
        fn concurrent_first_encodes_publish_one_slot() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(2_u64);
            let first = resource.alloc_in_shared_cold_table(&table);
            let second = resource.alloc_in_shared_cold_table(&table);
            let (first_id, second_id) = (first.id(), second.id());
            let a = resource.publish(table.table_id(), None, first);
            let b = resource.publish(table.table_id(), None, second);
            assert_eq!((a.id(), b.id()), (first_id, first_id));
            assert!(!table.is_live(second_id), "the losing slot retires");
            assert_eq!(table.live_count(), 1);
            assert_eq!(kept_tables(&resource), 1);
        }

        #[test]
        fn a_term_decoded_while_the_last_hold_dies_keeps_the_slot() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(3_u64);
            let term = resource.shared_cold_ref(&table);
            let id = term.id();
            // The last handle is going: its hold's count is zero, its keeps not yet dropped.
            let CoreResource { inner, hold } = resource;
            drop(inner);
            let dying = Arc::try_unwrap(hold).ok().expect("one handle");
            let revived = decode(&table, id);
            drop(term);
            drop(dying);
            assert!(table.is_live(id), "the new hold adopted the slot");
            assert_eq!(revived.shared_cold_ref(&table).id(), id);
            assert_eq!(revived.with_value(|v| *v), Ok(3));
        }

        #[test]
        fn a_dead_object_stays_dead_while_its_finalizer_waits() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(4_u64);
            let term = resource.shared_cold_ref(&table);
            let id = term.id();
            let weak = resource.downgrade();
            let CoreResource { inner, hold } = resource;
            drop(inner);
            let dying = Arc::try_unwrap(hold).ok().expect("one handle");
            drop(dying);
            drop(term);
            assert_eq!(
                table.pending_count(),
                1,
                "the finalizer still holds the payload"
            );
            assert!(weak.upgrade().is_none());
            assert!(
                table.custody(id).is_none(),
                "old bytes decode to a plain reference"
            );
            assert!(matches!(
                CoreResource::<u64>::from_shared_cold_table(&table, id),
                Err(ResourceError::AlreadyClosed)
            ));
            assert_eq!(table.drain_finalizers().drained_resources, 1);
        }

        #[test]
        fn a_weak_handle_upgrades_while_a_term_holds_the_object() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(5_u64);
            let term = resource.shared_cold_ref(&table);
            let weak = resource.downgrade();
            drop(resource);
            let upgraded = weak.upgrade().expect("a term holds the object");
            assert!(upgraded.shared_cold_ref(&table).same_custody(&term));
        }

        #[test]
        fn each_table_slot_dies_with_its_last_custody() {
            let a = SharedColdResourceTable::new();
            let b = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(6_u64);
            let in_a = resource.shared_cold_ref(&a);
            let in_b = resource.shared_cold_ref(&b);
            let (a_id, b_id) = (in_a.id(), in_b.id());
            drop(resource);
            drop(in_a);
            assert!(a.custody(a_id).is_none(), "B's term does not keep A's slot");
            drop(in_b);
            assert!(a.custody(a_id).is_none());
            assert!(b.custody(b_id).is_none());
            assert_eq!(a.pending_count() + b.pending_count(), 2);
            assert!(
                a.custody(a_id).is_none(),
                "B's queue does not revive A's bytes"
            );
            a.drain_finalizers();
            b.drain_finalizers();
        }

        #[test]
        fn an_explicitly_retired_slot_is_never_handed_out_again() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(7_u64);
            let term = resource.shared_cold_ref(&table);
            let retired = term.id();
            assert!(table.retire_handle(retired));
            // Steer the next allocation to the retired slot's shard so the new
            // custody reuses its index under a new generation.
            let fillers: Vec<ColdRef> = (1..32).map(|n| table.alloc_resource(n)).collect();
            let next = resource.shared_cold_ref(&table);
            assert_eq!(next.id().slot_idx, retired.slot_idx);
            assert_ne!(next.id(), retired);
            // The retired generation's last custody drops after the replacement.
            drop(term);
            assert!(table.is_live(next.id()));
            assert!(resource.shared_cold_ref(&table).same_custody(&next));
            assert_eq!(kept_tables(&resource), 1);
            drop(fillers);
        }

        #[test]
        fn a_handle_decoded_after_explicit_retirement_names_only_the_replacement() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(13_u64);
            let retired = resource.shared_cold_ref(&table);
            assert!(table.retire_handle(retired.id()));
            let replacement = resource.shared_cold_ref(&table);
            // The retired term stays alive; only terms hold the object now.
            drop(resource);
            let decoded = decode(&table, replacement.id());
            assert!(decoded.shared_cold_ref(&table).same_custody(&replacement));
            assert_eq!(kept_tables(&decoded), 1);
            drop(retired);
        }

        #[test]
        fn a_failed_weak_upgrade_publishes_no_hold_for_another_thread() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(14_u64);
            let weak = resource.downgrade();
            drop(resource.shared_cold_ref(&table));
            let CoreResource { inner, hold } = resource;
            drop(hold);
            // Only the finalizer queue and `inner` hold the payload now.
            assert_eq!(table.pending_count(), 1);
            // Thread A is between its weak attach and discarding the result...
            let first = CoreResource::join_or_adopt(&inner, Voucher::Weak);
            // ...when thread B upgrades the same object.
            let second = std::thread::scope(|scope| {
                scope
                    .spawn(|| weak.upgrade().is_some())
                    .join()
                    .expect("thread B")
            });
            assert!(first.is_none());
            assert!(
                !second,
                "B must not join a hold A published for a dead object"
            );
            drop(inner);
            assert_eq!(table.drain_finalizers().drained_resources, 1);
        }

        #[test]
        fn a_term_for_a_retired_slot_does_not_revive_a_weak_handle() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(15_u64);
            let weak = resource.downgrade();
            let term = resource.shared_cold_ref(&table);
            assert!(table.retire_handle(term.id()));
            drop(resource);
            // The retired term still names the custody, but the object is dead.
            assert!(weak.upgrade().is_none());
            drop(term);
            assert_eq!(table.drain_finalizers().drained_resources, 1);
        }

        #[test]
        fn closing_the_value_keeps_the_identity() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(8_u64);
            let term = resource.shared_cold_ref(&table);
            let id = term.id();
            resource.close();
            assert_eq!(resource.shared_cold_ref(&table).id(), id);
            let decoded = decode(&table, id);
            assert_eq!(
                decoded.with_value(|v| *v),
                Err(ResourceError::AlreadyClosed)
            );
            drop((resource, decoded, term));
            assert!(table.custody(id).is_none());
        }

        #[test]
        fn a_monitor_survives_while_rust_holds_the_resource() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(9_u64);
            let term = resource.shared_cold_ref(&table);
            let id = term.id();
            let monitor = ResourceMonitor {
                pid_raw: RawWord::pid(10, 1),
                ref_raw: RawWord::small(11),
            };
            assert!(table.add_monitor(id.slot_idx, id.generation, monitor));
            drop(term);
            assert_eq!(table.drain_finalizers().demonitored, Vec::new());
            assert_eq!(resource.shared_cold_ref(&table).id(), id);
            drop(resource);
            assert_eq!(table.drain_finalizers().demonitored, vec![monitor]);
        }

        #[test]
        fn a_dropped_tables_keep_is_pruned_by_the_next_encode() {
            let resource = CoreResource::new_unregistered(10_u64);
            let gone = SharedColdResourceTable::new();
            drop(resource.shared_cold_ref(&gone));
            drop(gone);
            let table = SharedColdResourceTable::new();
            let _term = resource.shared_cold_ref(&table);
            assert_eq!(kept_tables(&resource), 1);
            assert_eq!(
                lock_unpoisoned(&resource.inner.inner_ref().links)
                    .slots
                    .len(),
                1
            );
        }

        #[test]
        fn concurrent_encodes_and_decodes_name_one_slot_while_a_handle_lives() {
            let table = SharedColdResourceTable::new();
            let resource = CoreResource::new_unregistered(12_u64);
            let id = resource.shared_cold_ref(&table).id();
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        for _ in 0..2_000 {
                            let handle = decode(&table, id);
                            let term = handle.clone().shared_cold_ref(&table);
                            assert_eq!(term.id(), id);
                            drop(handle);
                            assert_eq!(resource.shared_cold_ref(&table).id(), id);
                            drop(term);
                        }
                    });
                }
            });
            assert!(table.is_live(id));
            assert_eq!(table.live_count(), 1);
        }
    }
}

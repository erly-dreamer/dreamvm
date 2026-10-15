//! Transactional declarations for linked native resource types.
//!
//! This is a representation-neutral coordination seam. A compatibility facade
//! may collect resource declarations at link time, stage them while its module
//! load callback runs, and publish the resulting immutable set only when the
//! owning code generation commits. It deliberately does not allocate resource
//! values or install a process-global `TypeId` map.
//!
//! # Rustler compatibility only
//!
//! Every public item in this module is cross-crate plumbing for Rustler's
//! resource registration and module-load protocol. It is public because proc
//! macro output, the code server, and the interpreter live in separate crates;
//! `#[doc(hidden)]` is not a security boundary. DREAM-native code should use
//! [`crate::Resource<T>`] and [`crate::ResourceRef`] instead; native type
//! registration and introspection use [`crate::NifResource`] and
//! [`crate::ResourceTypeInfo`].

use std::any::{Any, TypeId};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::native_resource::{
    ErasedNativeResource, NativeResourceAllocationKey, NativeResourceDownJob,
};

/// Hard correctness bound for resource types owned by one module generation.
///
/// Real NIF libraries conventionally register a handful of types. 1,024 keeps
/// accidental callback loops and generated inventories from creating an
/// unbounded transaction while leaving several orders of magnitude of headroom.
/// Rustler compatibility plumbing; native resources use [`crate::Resource<T>`].
pub const MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION: usize = 1_024;

/// Maximum Rustler resource auxiliary reservations admitted by one VM at once.
///
/// Each non-trivial allocation and active process monitor reserves one permit
/// before it becomes observable. The reservation guarantees final release or
/// target exit can enqueue without allocation or late failure; the scheduler
/// releases it after running or safely discarding the callback work.
pub const MAX_PENDING_NATIVE_RESOURCE_FINALIZERS: usize = 1_048_576;

const RETAINED_NATIVE_RESOURCE_FINALIZER_CAPACITY: usize = 1_024;

/// Type-erased Rustler destructor installed by the compatibility facade.
///
/// The function owns the payload exactly once and receives the retained exact
/// generation lease so callback-time allocation can be gated against purge.
#[doc(hidden)]
pub type NativeResourceDestructor = fn(
    Box<dyn Any + Send>,
    &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
    NativeResourceTypeLease,
);

/// Type-erased Rustler process-down callback installed by the compatibility facade.
///
/// The allocation remains strongly held by the scheduler job while this
/// function borrows its value. The retained exact generation lease preserves
/// callback-time allocation and purge behavior.
#[doc(hidden)]
pub type NativeResourceDown = fn(
    &dyn Any,
    &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
    NativeResourceTypeLease,
    dreamvm_term::Pid,
    dreamvm_bif_traits::LocalPidDomain,
    NativeResourceMonitor,
);

/// Opaque identity of one active Rustler resource monitor.
///
/// Tokens are unique across the process. The resource domain still validates
/// the exact allocation and canonical VM identity before accepting one, so a
/// copied token cannot move a monitor between resources or VMs.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NativeResourceMonitor {
    serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LocalNativeResourcePid {
    id: u32,
    serial: u32,
}

impl LocalNativeResourcePid {
    fn from_pid(
        pid: &dreamvm_term::Pid,
        domain: &dreamvm_bif_traits::LocalPidDomain,
    ) -> Option<Self> {
        if !domain.contains(pid) {
            return None;
        }
        let id = pid.id();
        let serial = pid.serial();
        Some(Self { id, serial })
    }
}

/// VM-wide process-liveness view used by Rustler resource monitors.
///
/// The process crate implements this for its shared live-pid set. Binding also
/// installs the resource domain as an exit listener so registration and target
/// death share one race protocol without routing synchronous scheduler
/// commands.
#[doc(hidden)]
pub trait NativeResourceProcessLiveness: Send + Sync {
    /// Whether `pid` still names a live process in this VM.
    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool;

    /// Install the one resource domain that receives successful removals.
    fn bind_native_resource_domain(&self, domain: Weak<NativeResourceDomain>);
}

/// Live scheduling capability available while a native load callback runs.
///
/// Kept deliberately narrower than a general process environment: the linked
/// callback may charge the caller through its compatibility facade, while the
/// interpreter retains ownership of scheduling policy and process state.
/// Rustler compatibility plumbing; DREAM-native callbacks receive their
/// ordinary explicit environment or process context.
pub trait NativeLoadTimeslice {
    /// Apply the facade's percentage contract and report whether the caller's
    /// live budget is exhausted.
    fn consume_timeslice(&mut self, percent: i32) -> bool;
}

/// Source-free Rustler callback invoked once by its admitted runtime purpose.
#[doc(hidden)]
pub type NativeNifCallCallback = fn(
    &mut dyn dreamvm_bif_traits::NifLoadProcessEnv,
    &mut dyn NativeLoadTimeslice,
    &[Arc<dreamvm_bif_traits::NifCallTermDocument>],
) -> dreamvm_bif_traits::NifCallOutcome;

/// Type-erased metadata for one Rustler-compatible linked resource type.
///
/// Generated Rustler registration code uses this compatibility seam.
/// DREAM-native code should use [`crate::Resource<T>`] and its ordinary Rust
/// type identity instead.
#[derive(Clone, Copy)]
pub struct NativeResourceRegistration {
    get_type_id: fn() -> TypeId,
    get_type_name: fn() -> &'static str,
    registered_name: Option<&'static str>,
    destructor: Option<NativeResourceDestructor>,
    needs_drop: bool,
    down_callback: Option<NativeResourceDown>,
}

impl std::fmt::Debug for NativeResourceRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeResourceRegistration")
            .field("type_name", &self.type_name())
            .field("registered_name", &self.name())
            .field("custom_destructor", &self.has_custom_destructor())
            .field("needs_drop", &self.needs_drop())
            .field("down_callback", &self.has_down_callback())
            .finish()
    }
}

impl NativeResourceRegistration {
    /// Describe `T` using its Rust type name as the native registration name.
    pub const fn new<T: Send + Sync + 'static>() -> Self {
        Self {
            get_type_id: TypeId::of::<T>,
            get_type_name: std::any::type_name::<T>,
            registered_name: None,
            destructor: None,
            needs_drop: std::mem::needs_drop::<T>(),
            down_callback: None,
        }
    }

    /// Override the name visible to the native compatibility facade.
    pub const fn with_name(self, name: &'static str) -> Self {
        Self {
            registered_name: Some(name),
            ..self
        }
    }

    /// Install the compatibility facade's env-taking destructor.
    ///
    /// Plain Rust [`Drop`] does not set this flag. It is supported by the
    /// allocation layer without a callback environment. A facade supplies a
    /// function only for an explicit callback such as Rustler's
    /// `Resource::destructor(self, env)`; the VM runs it through the
    /// scheduler-owned resource-finalizer environment.
    #[doc(hidden)]
    pub const fn with_destructor(self, destructor: Option<NativeResourceDestructor>) -> Self {
        Self { destructor, ..self }
    }

    /// Install the compatibility facade's process-down callback.
    ///
    /// A facade should select this from its resource trait's explicit
    /// callback-presence constant rather than infer it from ordinary Rust
    /// methods.
    #[doc(hidden)]
    pub const fn with_down_callback(self, down_callback: Option<NativeResourceDown>) -> Self {
        Self {
            down_callback,
            ..self
        }
    }

    /// Rust identity of the declared type.
    pub fn type_id(self) -> TypeId {
        (self.get_type_id)()
    }

    /// Fully-qualified Rust type name, independent of a registration override.
    pub fn type_name(self) -> &'static str {
        (self.get_type_name)()
    }

    /// Name used by the native registration protocol.
    pub fn name(self) -> &'static str {
        self.registered_name.unwrap_or_else(self.get_type_name)
    }

    /// Whether this type requested an env-taking destructor callback.
    pub const fn has_custom_destructor(self) -> bool {
        self.destructor.is_some()
    }

    /// Whether ordinary Rust destruction makes this type non-trivial.
    pub const fn needs_drop(self) -> bool {
        self.needs_drop
    }

    /// Type-erased callback installed for this registration, when any.
    #[doc(hidden)]
    pub const fn destructor(self) -> Option<NativeResourceDestructor> {
        self.destructor
    }

    /// Whether this type requested a process-down callback.
    pub const fn has_down_callback(self) -> bool {
        self.down_callback.is_some()
    }

    /// Type-erased callback installed for this registration, when any.
    #[doc(hidden)]
    pub const fn down_callback(self) -> Option<NativeResourceDown> {
        self.down_callback
    }
}

/// One auto-registration declaration owned by a linked native module.
///
/// The module and native implementation keys prevent another linked crate's
/// declaration from leaking into this module's load transaction.
/// This is generated Rustler compatibility plumbing; DREAM-native code should
/// use [`crate::Resource<T>`] rather than submit this inventory row manually.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct NativeResourceDeclaration {
    /// BEAM module that owns the resource type.
    pub module: &'static str,
    /// Linked Rust crate that submitted the declaration.
    pub native_impl: &'static str,
    /// Type metadata staged during module initialization.
    pub registration: NativeResourceRegistration,
}

inventory::collect!(NativeResourceDeclaration);

/// A Rustler resource-registration failure that aborts the current load
/// transaction.
///
/// Compatibility-only result; DREAM-native resources use
/// [`crate::ResourceError`] and [`crate::Resource<T>`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeResourceRegistrationError {
    /// Two registrations in one module generation selected the same name.
    DuplicateName {
        /// Conflicting registration name.
        name: &'static str,
    },
    /// The generation reached its hard resource-type correctness bound.
    TooManyTypes {
        /// Maximum distinct registration names accepted in one generation.
        limit: usize,
    },
}

impl std::fmt::Display for NativeResourceRegistrationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateName { name } => write!(
                formatter,
                "native resource type name {name:?} is registered more than once"
            ),
            Self::TooManyTypes { limit } => write!(
                formatter,
                "native module generation cannot register more than {limit} resource types"
            ),
        }
    }
}

impl std::error::Error for NativeResourceRegistrationError {}

/// VM-local identity and searchable type table shared by one VM's resource sets.
///
/// Identity is the allocation, not a numeric process-global id. Keeping this
/// token opaque lets a compatibility facade reject cross-VM resource terms
/// without installing a global `TypeId` registry. Searchable entries retain
/// their exact generation only weakly.
/// Rustler compatibility plumbing. DREAM-native code should use
/// [`crate::Resource<T>`] and [`crate::ResourceRef`]; native type registration
/// and introspection use [`crate::NifResource`] and
/// [`crate::ResourceTypeInfo`].
#[doc(hidden)]
pub struct NativeResourceDomain {
    searchable: Mutex<HashMap<(&'static str, &'static str), Weak<NativeResourceSet>>>,
    magic_references:
        Mutex<HashMap<dreamvm_term::LocalRefIdentityKey, NativeResourceMagicReferenceEntry>>,
    finalizers: Mutex<NativeResourceFinalizerState>,
    finalizers_pending: AtomicBool,
    monitors_active: AtomicBool,
}

static NEXT_NATIVE_RESOURCE_MONITOR: AtomicU64 = AtomicU64::new(1);

impl NativeResourceDomain {
    /// Mint one resource identity domain for a VM owner such as `CodeServer`.
    #[doc(hidden)]
    pub fn new() -> Self {
        Self {
            searchable: Mutex::new(HashMap::new()),
            magic_references: Mutex::new(HashMap::new()),
            finalizers: Mutex::new(NativeResourceFinalizerState::default()),
            finalizers_pending: AtomicBool::new(false),
            monitors_active: AtomicBool::new(false),
        }
    }

    /// Make this VM's identity classifier aware of the domain's weak resource
    /// recovery table.
    #[doc(hidden)]
    pub fn bind_identity_domain(
        self: &Arc<Self>,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) {
        let recovery: Arc<dyn dreamvm_term::MagicReferenceRecovery> = self.clone();
        identity_domain.bind_magic_reference_recovery(Arc::downgrade(&recovery));
    }

    pub(crate) fn save_magic_reference(
        &self,
        resource: &ErasedNativeResource,
        reference: &dreamvm_term::Ref,
    ) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
        let Some(key) = reference.exact_local_identity_key() else {
            return Err(dreamvm_term::MagicReferenceSaveError::IdentityMismatch);
        };
        if resource.reference().exact_local_identity_key().as_ref() != Some(&key) {
            return Err(dreamvm_term::MagicReferenceSaveError::IdentityMismatch);
        }

        let allocation = resource.allocation();
        let allocation_key = NativeResourceAllocationKey::from_lease(allocation);
        let mut entries = self
            .magic_references
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = entries.get(&key)
            && let Some(existing_allocation) = existing.allocation.upgrade()
        {
            if existing_allocation.same_allocation(allocation) {
                return Ok(());
            }
            return Err(dreamvm_term::MagicReferenceSaveError::IdentityCollision);
        }
        entries.insert(
            key,
            NativeResourceMagicReferenceEntry {
                allocation: allocation.downgrade(),
                allocation_key,
            },
        );
        Ok(())
    }

    pub(crate) fn remove_magic_reference(
        &self,
        reference: &dreamvm_term::Ref,
        allocation_key: NativeResourceAllocationKey,
    ) {
        let Some(key) = reference.exact_local_identity_key() else {
            return;
        };
        let mut entries = self
            .magic_references
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entries
            .get(&key)
            .is_some_and(|entry| entry.allocation_key == allocation_key)
        {
            entries.remove(&key);
        }
    }

    /// Bind the VM's shared local-pid identity and liveness view.
    ///
    /// Called once during primary scheduler construction. Repeating the bind
    /// with the same VM handles is harmless; attempting to move a resource
    /// domain between independently constructed VMs is an invariant violation.
    #[doc(hidden)]
    pub fn bind_process_liveness<L>(
        self: &Arc<Self>,
        pid_domain: dreamvm_bif_traits::LocalPidDomain,
        liveness: Arc<L>,
    ) where
        L: NativeResourceProcessLiveness + 'static,
    {
        let liveness: Arc<dyn NativeResourceProcessLiveness> = liveness;
        {
            let mut state = self
                .finalizers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(bound) = &state.pid_domain {
                assert!(
                    bound.same_vm(&pid_domain),
                    "native resource domain cannot move between local-pid domains"
                );
            } else {
                state.pid_domain = Some(pid_domain);
            }
            if let Some(bound) = state.process_liveness.as_ref().and_then(Weak::upgrade) {
                assert!(
                    Arc::ptr_eq(&bound, &liveness),
                    "native resource domain cannot replace its process-liveness view"
                );
            } else {
                state.process_liveness = Some(Arc::downgrade(&liveness));
            }
        }
        liveness.bind_native_resource_domain(Arc::downgrade(self));
    }

    /// Attach one scheduler capable of running destructor auxiliary work.
    ///
    /// The first attachment starts admission. The primary attachment owns the
    /// transition to stopping; sibling detachments acknowledge shutdown.
    #[doc(hidden)]
    pub fn attach_scheduler(
        self: &Arc<Self>,
        primary: bool,
        notify: Arc<tokio::sync::Notify>,
    ) -> NativeResourceSchedulerLease {
        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Check every attachment invariant BEFORE touching `state`. These are
        // internal-invariant panics (a DREAM assembly bug, not an ordinary-use
        // failure), and the domain lock recovers from poisoning, so a panic
        // partway through the mutations would hand the next caller a domain
        // that counts a scheduler which never attached. Validating first means
        // the recovered state is always the pre-call state.
        assert!(
            matches!(
                state.lifecycle,
                NativeResourceDomainLifecycle::Unattached | NativeResourceDomainLifecycle::Running
            ),
            "native resource scheduler cannot attach after shutdown begins"
        );
        assert!(
            !(primary && state.primary_attached),
            "native resource domain can have only one primary scheduler"
        );
        let schedulers = state
            .schedulers
            .checked_add(1)
            .expect("native resource scheduler count exhausted");
        let attachment = state.next_attachment;
        let next_attachment = attachment
            .checked_add(1)
            .expect("native resource scheduler attachment identity exhausted");

        state.lifecycle = NativeResourceDomainLifecycle::Running;
        state.schedulers = schedulers;
        state.primary_attached |= primary;
        state.next_attachment = next_attachment;
        state.notifiers.push((attachment, Arc::downgrade(&notify)));
        NativeResourceSchedulerLease {
            domain: Arc::clone(self),
            primary,
            attachment,
        }
    }

    /// Reject new allocations while continuing to accept already-reserved
    /// final releases.
    #[doc(hidden)]
    pub fn begin_stopping(&self) {
        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.lifecycle == NativeResourceDomainLifecycle::Running {
            state.lifecycle = NativeResourceDomainLifecycle::Stopping;
            cancel_all_monitors_locked(&mut state);
            self.monitors_active.store(false, Ordering::Release);
        }
        notify_one(&mut state);
    }

    /// Whether scheduler auxiliary work remains pending for this VM.
    #[doc(hidden)]
    pub fn has_pending_finalizers(&self) -> bool {
        self.finalizers_pending.load(Ordering::Acquire)
    }

    /// Run at most `limit` finalizers on the calling scheduler.
    ///
    /// Returns the number run. A remaining backlog preserves the pending bit
    /// and posts another wake; the last drain clears it under the queue lock.
    #[doc(hidden)]
    pub fn drain_finalizers(
        &self,
        env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
        limit: usize,
    ) -> usize {
        let mut drained = 0;
        while drained < limit {
            let job = {
                let mut state = self
                    .finalizers
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(job) = state.queue.pop_front() else {
                    self.finalizers_pending.store(false, Ordering::Release);
                    finish_stopped_if_ready(&mut state);
                    break;
                };
                job
            };
            job.run(env);
            drained += 1;
            let mut state = self
                .finalizers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.reservations = state
                .reservations
                .checked_sub(1)
                .expect("drained native resource finalizer must own a reservation");
            release_idle_queue_storage(&mut state);
            finish_stopped_if_ready(&mut state);
        }
        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.queue.is_empty() {
            self.finalizers_pending.store(false, Ordering::Release);
        } else {
            self.finalizers_pending.store(true, Ordering::Release);
            notify_one(&mut state);
        }
        finish_stopped_if_ready(&mut state);
        drained
    }

    pub(crate) fn reserve_finalizer(
        &self,
        has_custom_destructor: bool,
    ) -> Result<NativeResourceFinalizerPermit, NativeResourceFinalizerAdmissionError> {
        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let unattached_drop_fallback = state.lifecycle == NativeResourceDomainLifecycle::Unattached
            && state.schedulers == 0
            && !has_custom_destructor;
        if !unattached_drop_fallback
            && (state.lifecycle != NativeResourceDomainLifecycle::Running || state.schedulers == 0)
        {
            return Err(NativeResourceFinalizerAdmissionError::NotRunning);
        }
        reserve_finalizer_locked(&mut state)?;
        Ok(NativeResourceFinalizerPermit)
    }

    pub(crate) fn reserve_callback_finalizer(
        &self,
        callback_gate: &NativeResourceTypeLease,
        allocation: &NativeResourceTypeLease,
    ) -> Result<Option<NativeResourceFinalizerPermit>, NativeResourceFinalizerAdmissionError> {
        assert!(
            std::ptr::eq(self, callback_gate.domain().as_ref())
                && Arc::ptr_eq(callback_gate.domain(), allocation.domain()),
            "callback resource allocation must stay inside one VM domain"
        );
        let searchable = self
            .searchable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let exact_generation_is_searchable = searchable
            .get(&(callback_gate.module(), callback_gate.name()))
            .is_some_and(|owner| std::ptr::eq(owner.as_ptr(), Arc::as_ptr(&callback_gate.owner)));
        if !exact_generation_is_searchable {
            return Err(NativeResourceFinalizerAdmissionError::GenerationNotSearchable);
        }

        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.lifecycle != NativeResourceDomainLifecycle::Running || state.schedulers == 0 {
            return Err(NativeResourceFinalizerAdmissionError::NotRunning);
        }
        if !allocation.requires_finalization() {
            return Ok(None);
        }
        reserve_finalizer_locked(&mut state)?;
        Ok(Some(NativeResourceFinalizerPermit))
    }

    pub(crate) fn enqueue_finalizer(&self, job: NativeResourceFinalizer) {
        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.schedulers == 0
            || matches!(
                state.lifecycle,
                NativeResourceDomainLifecycle::Unattached | NativeResourceDomainLifecycle::Stopped
            )
        {
            state.reservations = state
                .reservations
                .checked_sub(1)
                .expect("fallback native resource finalizer must own a reservation");
            release_idle_queue_storage(&mut state);
            drop(state);
            job.fallback_drop();
            return;
        }
        state.queue.push_back(NativeResourceAuxJob::Finalizer(job));
        self.finalizers_pending.store(true, Ordering::Release);
        notify_one(&mut state);
    }

    pub(crate) fn monitor_process(
        &self,
        allocation: &dreamvm_term::NativeResourceAllocationLease,
        lease: &NativeResourceTypeLease,
        pid: &dreamvm_term::Pid,
    ) -> Option<NativeResourceMonitor> {
        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.lifecycle != NativeResourceDomainLifecycle::Running || state.schedulers == 0 {
            return None;
        }
        let bound_domain = state.pid_domain.clone()?;
        let target_key = LocalNativeResourcePid::from_pid(pid, &bound_domain)?;
        let liveness = state.process_liveness.as_ref()?.upgrade()?;
        lease.registration.down_callback()?;
        let allocation_key = NativeResourceAllocationKey::from_lease(allocation);

        let monitor = NativeResourceMonitor {
            serial: NEXT_NATIVE_RESOURCE_MONITOR
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                    current.checked_add(1)
                })
                .expect("native resource monitor identity exhausted"),
        };
        if reserve_finalizer_locked(&mut state).is_err() {
            return None;
        }
        if reserve_monitor_indexes_locked(&mut state, allocation_key, target_key).is_err() {
            release_reservation_locked(&mut state);
            return None;
        }
        state.monitors.insert(
            monitor,
            NativeResourceMonitorEntry {
                allocation: allocation.downgrade(),
                allocation_key,
                target: pid.clone(),
                target_key,
                pid_domain: bound_domain,
            },
        );
        state.by_target.entry(target_key).or_default().push(monitor);
        state
            .by_allocation
            .entry(allocation_key)
            .or_default()
            .push(monitor);
        // Publish before the liveness read. If target exit removed the pid
        // after this registration entered the domain, its fast path must wait
        // for the domain lock and observe either this monitor or its rollback.
        self.monitors_active.store(true, Ordering::Release);

        // This read is the registration linearization point. Process exit
        // removes the pid from the same shared live set before entering this
        // domain. Holding the domain lock here means a dead-before-registration
        // target rolls back and returns failure, while a successful observation
        // guarantees a later exit finds the monitor.
        if !liveness.is_process_alive(pid) {
            remove_monitor_locked(&mut state, monitor);
            self.monitors_active
                .store(!state.monitors.is_empty(), Ordering::Release);
            return None;
        }
        Some(monitor)
    }

    pub(crate) fn demonitor_process(
        &self,
        allocation: NativeResourceAllocationKey,
        monitor: NativeResourceMonitor,
        caller_domain: Option<&dreamvm_bif_traits::LocalPidDomain>,
    ) -> bool {
        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if caller_domain.is_some_and(|caller| {
            !state
                .pid_domain
                .as_ref()
                .is_some_and(|bound| bound.same_vm(caller))
        }) {
            return false;
        }
        if !state
            .monitors
            .get(&monitor)
            .is_some_and(|entry| entry.allocation_key == allocation)
        {
            return false;
        }
        remove_monitor_locked(&mut state, monitor);
        self.monitors_active
            .store(!state.monitors.is_empty(), Ordering::Release);
        true
    }

    pub(crate) fn cancel_allocation_monitors(&self, allocation: NativeResourceAllocationKey) {
        #[cfg(test)]
        if option_env!("DREAM_MONITOR_COHORT").is_some() {
            return self.cancel_allocation_monitors_cohort(allocation);
        }
        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let monitors = state.by_allocation.remove(&allocation).unwrap_or_default();
        for monitor in monitors {
            let Some(entry) = state.monitors.remove(&monitor) else {
                continue;
            };
            remove_monitor_from_target_locked(&mut state, entry.target_key, monitor);
            release_reservation_locked(&mut state);
        }
        self.monitors_active
            .store(!state.monitors.is_empty(), Ordering::Release);
    }

    #[cfg(test)]
    fn cancel_allocation_monitors_cohort(&self, allocation: NativeResourceAllocationKey) {
        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let monitors = state.by_allocation.remove(&allocation).unwrap_or_default();
        for &monitor in &monitors {
            let Some(entry) = state.monitors.remove(&monitor) else {
                continue;
            };
            // Small cohorts retain single-token cleanup: batching searches cost
            // more than their short compactions in mixed-index controls.
            if monitors.len() <= 16 {
                remove_monitor_from_target_locked(&mut state, entry.target_key, monitor);
            } else {
                remove_monitor_cohort_from_index(
                    &mut state.by_target,
                    entry.target_key,
                    monitor,
                    &monitors,
                );
            }
            release_reservation_locked(&mut state);
        }
        self.monitors_active
            .store(!state.monitors.is_empty(), Ordering::Release);
    }

    /// Notify resource monitors that a local target has left the VM live set.
    ///
    /// The live-set hook calls this only after a successful removal. A weak
    /// allocation that can still be upgraded becomes a strong borrowed callback
    /// job; if final allocation drop already won, the monitor is silently
    /// removed, matching ERTS's destructor-vs-exit race.
    #[doc(hidden)]
    pub fn process_exited(&self, pid: &dreamvm_term::Pid) {
        #[cfg(test)]
        if option_env!("DREAM_MONITOR_COHORT").is_some() {
            return self.process_exited_cohort(pid);
        }
        if !self.monitors_active.load(Ordering::Acquire) {
            return;
        }
        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(target_key) = state
            .pid_domain
            .as_ref()
            .and_then(|domain| LocalNativeResourcePid::from_pid(pid, domain))
        else {
            return;
        };
        let monitors = state.by_target.remove(&target_key).unwrap_or_default();
        let mut queued = false;
        for monitor in monitors {
            let Some(entry) = state.monitors.remove(&monitor) else {
                continue;
            };
            remove_monitor_from_allocation_locked(&mut state, entry.allocation_key, monitor);
            if state.lifecycle == NativeResourceDomainLifecycle::Running
                && let Some(allocation) = entry.allocation.upgrade()
            {
                state
                    .queue
                    .push_back(NativeResourceAuxJob::Down(NativeResourceDownJob::new(
                        allocation,
                        entry.target,
                        entry.pid_domain,
                        monitor,
                    )));
                queued = true;
            } else {
                release_reservation_locked(&mut state);
            }
        }
        if queued {
            self.finalizers_pending.store(true, Ordering::Release);
            notify_one(&mut state);
        }
        self.monitors_active
            .store(!state.monitors.is_empty(), Ordering::Release);
    }

    #[cfg(test)]
    fn process_exited_cohort(&self, pid: &dreamvm_term::Pid) {
        if !self.monitors_active.load(Ordering::Acquire) {
            return;
        }
        let mut state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(target_key) = state
            .pid_domain
            .as_ref()
            .and_then(|domain| LocalNativeResourcePid::from_pid(pid, domain))
        else {
            return;
        };
        let monitors = state.by_target.remove(&target_key).unwrap_or_default();
        let mut queued = false;
        for &monitor in &monitors {
            let Some(entry) = state.monitors.remove(&monitor) else {
                continue;
            };
            // Small cohorts retain single-token cleanup: batching searches cost
            // more than their short compactions in mixed-index controls.
            if monitors.len() <= 16 {
                remove_monitor_from_allocation_locked(&mut state, entry.allocation_key, monitor);
            } else {
                remove_monitor_cohort_from_index(
                    &mut state.by_allocation,
                    entry.allocation_key,
                    monitor,
                    &monitors,
                );
            }
            if state.lifecycle == NativeResourceDomainLifecycle::Running
                && let Some(allocation) = entry.allocation.upgrade()
            {
                state
                    .queue
                    .push_back(NativeResourceAuxJob::Down(NativeResourceDownJob::new(
                        allocation,
                        entry.target,
                        entry.pid_domain,
                        monitor,
                    )));
                queued = true;
            } else {
                release_reservation_locked(&mut state);
            }
        }
        if queued {
            self.finalizers_pending.store(true, Ordering::Release);
            notify_one(&mut state);
        }
        self.monitors_active
            .store(!state.monitors.is_empty(), Ordering::Release);
    }
}

impl dreamvm_term::MagicReferenceRecovery for NativeResourceDomain {
    fn recover_magic_reference(
        &self,
        reference: &dreamvm_term::Ref,
    ) -> Option<dreamvm_term::MagicPayload> {
        let key = reference.exact_local_identity_key()?;
        let allocation = {
            let mut entries = self
                .magic_references
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let allocation = entries.get(&key)?.allocation.upgrade();
            if allocation.is_none() {
                entries.remove(&key);
            }
            allocation
        }?;
        Some(ErasedNativeResource::from_allocation(allocation).magic_payload())
    }
}

impl std::fmt::Debug for NativeResourceDomain {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self
            .finalizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        formatter
            .debug_struct("NativeResourceDomain")
            .field("lifecycle", &state.lifecycle)
            .field("schedulers", &state.schedulers)
            .field("queued_finalizers", &state.queue.len())
            .field("finalizer_reservations", &state.reservations)
            .field("active_monitors", &state.monitors.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeResourceDomainLifecycle {
    Unattached,
    Running,
    Stopping,
    Stopped,
}

struct NativeResourceFinalizerState {
    lifecycle: NativeResourceDomainLifecycle,
    schedulers: usize,
    primary_attached: bool,
    reservations: usize,
    queue: VecDeque<NativeResourceAuxJob>,
    pid_domain: Option<dreamvm_bif_traits::LocalPidDomain>,
    process_liveness: Option<Weak<dyn NativeResourceProcessLiveness>>,
    monitors: HashMap<NativeResourceMonitor, NativeResourceMonitorEntry>,
    by_target: HashMap<LocalNativeResourcePid, Vec<NativeResourceMonitor>>,
    by_allocation: HashMap<NativeResourceAllocationKey, Vec<NativeResourceMonitor>>,
    notifiers: Vec<(u64, Weak<tokio::sync::Notify>)>,
    next_notifier: usize,
    next_attachment: u64,
}

impl Default for NativeResourceFinalizerState {
    fn default() -> Self {
        Self {
            lifecycle: NativeResourceDomainLifecycle::Unattached,
            schedulers: 0,
            primary_attached: false,
            reservations: 0,
            queue: VecDeque::new(),
            pid_domain: None,
            process_liveness: None,
            monitors: HashMap::new(),
            by_target: HashMap::new(),
            by_allocation: HashMap::new(),
            notifiers: Vec::new(),
            next_notifier: 0,
            next_attachment: 1,
        }
    }
}

struct NativeResourceMonitorEntry {
    allocation: dreamvm_term::WeakNativeResourceAllocationLease,
    allocation_key: NativeResourceAllocationKey,
    target: dreamvm_term::Pid,
    target_key: LocalNativeResourcePid,
    pid_domain: dreamvm_bif_traits::LocalPidDomain,
}

struct NativeResourceMagicReferenceEntry {
    allocation: dreamvm_term::WeakNativeResourceAllocationLease,
    allocation_key: NativeResourceAllocationKey,
}

enum NativeResourceAuxJob {
    Finalizer(NativeResourceFinalizer),
    Down(NativeResourceDownJob),
}

impl NativeResourceAuxJob {
    fn run(self, env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv) {
        match self {
            Self::Finalizer(job) => job.run(env),
            Self::Down(job) => job.run(env),
        }
    }

    fn fallback_drop(self) {
        match self {
            Self::Finalizer(job) => job.fallback_drop(),
            Self::Down(job) => drop(job),
        }
    }
}

fn reserve_monitor_indexes_locked(
    state: &mut NativeResourceFinalizerState,
    allocation: NativeResourceAllocationKey,
    target: LocalNativeResourcePid,
) -> Result<(), NativeResourceFinalizerAdmissionError> {
    state
        .monitors
        .try_reserve(1)
        .map_err(|_| NativeResourceFinalizerAdmissionError::Storage)?;
    if !state.by_target.contains_key(&target) {
        state
            .by_target
            .try_reserve(1)
            .map_err(|_| NativeResourceFinalizerAdmissionError::Storage)?;
    }
    state
        .by_target
        .entry(target)
        .or_default()
        .try_reserve(1)
        .map_err(|_| NativeResourceFinalizerAdmissionError::Storage)?;
    if !state.by_allocation.contains_key(&allocation) {
        state
            .by_allocation
            .try_reserve(1)
            .map_err(|_| NativeResourceFinalizerAdmissionError::Storage)?;
    }
    state
        .by_allocation
        .entry(allocation)
        .or_default()
        .try_reserve(1)
        .map_err(|_| NativeResourceFinalizerAdmissionError::Storage)
}

fn remove_monitor_locked(state: &mut NativeResourceFinalizerState, monitor: NativeResourceMonitor) {
    let Some(entry) = state.monitors.remove(&monitor) else {
        return;
    };
    remove_monitor_from_target_locked(state, entry.target_key, monitor);
    remove_monitor_from_allocation_locked(state, entry.allocation_key, monitor);
    release_reservation_locked(state);
}

fn remove_monitor_from_target_locked(
    state: &mut NativeResourceFinalizerState,
    target: LocalNativeResourcePid,
    monitor: NativeResourceMonitor,
) {
    let remove_key = if let Some(monitors) = state.by_target.get_mut(&target) {
        monitors.retain(|candidate| *candidate != monitor);
        monitors.is_empty()
    } else {
        false
    };
    if remove_key {
        state.by_target.remove(&target);
    }
}

fn remove_monitor_from_allocation_locked(
    state: &mut NativeResourceFinalizerState,
    allocation: NativeResourceAllocationKey,
    monitor: NativeResourceMonitor,
) {
    let remove_key = if let Some(monitors) = state.by_allocation.get_mut(&allocation) {
        monitors.retain(|candidate| *candidate != monitor);
        monitors.is_empty()
    } else {
        false
    };
    if remove_key {
        state.by_allocation.remove(&allocation);
    }
}

// Both indexes append the same checked, monotone serial under the domain
// mutex. Retain/remove preserve that order, including rollback and demonitor
// gaps. Filter each opposite bucket only on its first still-present cohort
// member; later members skip a bucket already reduced to unrelated survivors.
#[cfg(test)]
fn remove_monitor_cohort_from_index<K: Eq + std::hash::Hash>(
    index: &mut HashMap<K, Vec<NativeResourceMonitor>>,
    key: K,
    member: NativeResourceMonitor,
    cohort: &[NativeResourceMonitor],
) {
    let remove_key = if let Some(monitors) = index.get_mut(&key) {
        if monitors.len() <= 1 {
            // Fan-in/out has singleton opposite buckets: avoid searching the
            // entire cohort for a removal the original predicate handles once.
            monitors.retain(|candidate| *candidate != member);
        } else if monitors
            .binary_search_by_key(&member.serial, |id| id.serial)
            .is_ok()
        {
            monitors.retain(|candidate| {
                cohort
                    .binary_search_by_key(&candidate.serial, |id| id.serial)
                    .is_err()
            });
        }
        monitors.is_empty()
    } else {
        false
    };
    if remove_key {
        index.remove(&key);
    }
}

fn release_reservation_locked(state: &mut NativeResourceFinalizerState) {
    state.reservations = state
        .reservations
        .checked_sub(1)
        .expect("native resource monitor must own a scheduler-queue reservation");
    release_idle_queue_storage(state);
    finish_stopped_if_ready(state);
}

fn cancel_all_monitors_locked(state: &mut NativeResourceFinalizerState) {
    // Resolve the reservation accounting BEFORE clearing the tables. The
    // underflow is an internal-invariant panic, and the domain lock recovers
    // from poisoning, so clearing first would leave the recovered state with
    // emptied monitor tables and a reservation count that still charges for
    // them.
    let count = state.monitors.len();
    let reservations = state
        .reservations
        .checked_sub(count)
        .expect("active native resource monitors must own queue reservations");
    state.monitors.clear();
    state.by_target.clear();
    state.by_allocation.clear();
    state.reservations = reservations;
    release_idle_queue_storage(state);
}

fn notify_one(state: &mut NativeResourceFinalizerState) {
    state
        .notifiers
        .retain(|(_, notify)| notify.strong_count() != 0);
    if state.notifiers.is_empty() {
        return;
    }
    let index = state.next_notifier % state.notifiers.len();
    state.next_notifier = state.next_notifier.wrapping_add(1);
    if let Some(notify) = state.notifiers[index].1.upgrade() {
        notify.notify_one();
    }
}

fn reserve_finalizer_locked(
    state: &mut NativeResourceFinalizerState,
) -> Result<(), NativeResourceFinalizerAdmissionError> {
    if state.reservations == MAX_PENDING_NATIVE_RESOURCE_FINALIZERS {
        return Err(NativeResourceFinalizerAdmissionError::Capacity);
    }
    let next_reservations = state.reservations + 1;
    if state.queue.capacity() < next_reservations {
        // Grow geometrically while retaining `try_reserve_exact`'s typed
        // failure. Reserving one slot at a time would make a long-lived
        // resource population repeatedly resize an otherwise-empty queue.
        let target_capacity = next_reservations
            .next_power_of_two()
            .min(MAX_PENDING_NATIVE_RESOURCE_FINALIZERS);
        state
            .queue
            .try_reserve_exact(target_capacity - state.queue.len())
            .map_err(|_| NativeResourceFinalizerAdmissionError::Storage)?;
    }
    state.reservations = next_reservations;
    Ok(())
}

fn finish_stopped_if_ready(state: &mut NativeResourceFinalizerState) {
    if state.lifecycle == NativeResourceDomainLifecycle::Stopping
        && state.schedulers == 0
        && state.queue.is_empty()
    {
        state.lifecycle = NativeResourceDomainLifecycle::Stopped;
    }
}

fn release_idle_queue_storage(state: &mut NativeResourceFinalizerState) {
    if state.reservations == 0
        && state.queue.is_empty()
        && state.queue.capacity() > RETAINED_NATIVE_RESOURCE_FINALIZER_CAPACITY
    {
        state.queue = VecDeque::new();
    }
}

/// Scheduler attachment acknowledgement for one VM finalizer queue.
#[doc(hidden)]
pub struct NativeResourceSchedulerLease {
    domain: Arc<NativeResourceDomain>,
    primary: bool,
    attachment: u64,
}

impl Drop for NativeResourceSchedulerLease {
    fn drop(&mut self) {
        let mut fallback = VecDeque::new();
        {
            let mut state = self
                .domain
                .finalizers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.primary && state.lifecycle == NativeResourceDomainLifecycle::Running {
                state.lifecycle = NativeResourceDomainLifecycle::Stopping;
                cancel_all_monitors_locked(&mut state);
                self.domain.monitors_active.store(false, Ordering::Release);
            }
            if self.primary {
                state.primary_attached = false;
            }
            state
                .notifiers
                .retain(|(attachment, _)| *attachment != self.attachment);
            if !state.notifiers.is_empty() {
                state.next_notifier %= state.notifiers.len();
            } else {
                state.next_notifier = 0;
            }
            state.schedulers = state
                .schedulers
                .checked_sub(1)
                .expect("native resource scheduler lease must be attached");
            if state.schedulers == 0 {
                cancel_all_monitors_locked(&mut state);
                self.domain.monitors_active.store(false, Ordering::Release);
                std::mem::swap(&mut fallback, &mut state.queue);
                self.domain
                    .finalizers_pending
                    .store(false, Ordering::Release);
            }
            finish_stopped_if_ready(&mut state);
        }
        for job in fallback {
            job.fallback_drop();
            let mut state = self
                .domain
                .finalizers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.reservations = state
                .reservations
                .checked_sub(1)
                .expect("fallback native resource finalizer must own a reservation");
            release_idle_queue_storage(&mut state);
            finish_stopped_if_ready(&mut state);
        }
    }
}

pub(crate) struct NativeResourceFinalizerPermit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeResourceFinalizerAdmissionError {
    NotRunning,
    GenerationNotSearchable,
    Capacity,
    Storage,
}

pub(crate) struct NativeResourceFinalizer {
    pub(crate) value: Box<dyn Any + Send>,
    pub(crate) lease: NativeResourceTypeLease,
}

impl NativeResourceFinalizer {
    fn run(self, env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv) {
        if let Some(destructor) = self.lease.registration.destructor() {
            let _caught_dispatch = crate::native_panic::CaughtDispatch::new();
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                destructor(self.value, env, self.lease);
            })) {
                std::mem::forget(payload);
            }
        } else {
            drop_native_value(self.value);
        }
    }

    fn fallback_drop(self) {
        drop_native_value(self.value);
    }
}

pub(crate) fn drop_native_value(value: Box<dyn Any + Send>) {
    let _caught_dispatch = crate::native_panic::CaughtDispatch::new();
    if let Err(payload) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(value)))
    {
        std::mem::forget(payload);
    }
}

/// Operation requested while opening a Rustler-compatible linked resource
/// type.
///
/// Compatibility-only protocol; DREAM-native code constructs
/// [`crate::Resource<T>`] directly.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeResourceOpenMode {
    /// Create a new `(BEAM module, registered name)` type.
    Create,
    /// Inherit an existing type and its instances.
    Takeover,
}

/// A committed Rustler-compatible resource set could not enter its VM's
/// searchable type table.
///
/// Compatibility-only result; DREAM-native resources use
/// [`crate::ResourceError`].
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeResourceOpenError {
    /// CREATE found a still-searchable type with the same module-local name.
    AlreadyExists {
        /// BEAM module that owns the conflicting name.
        module: &'static str,
        /// Registered resource type name.
        name: &'static str,
    },
    /// DREAM does not implement OTP's callback/instance takeover protocol.
    UnsupportedTakeover {
        /// BEAM module whose resource set requested takeover.
        module: &'static str,
    },
}

impl std::fmt::Display for NativeResourceOpenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyExists { module, name } => write!(
                formatter,
                "native resource type {module}:{name} already exists in this VM"
            ),
            Self::UnsupportedTakeover { module } => write!(
                formatter,
                "native resource type takeover is unsupported for module {module}"
            ),
        }
    }
}

impl std::error::Error for NativeResourceOpenError {}

/// Immutable native resource types owned by one loaded module generation.
///
/// Before publication the set is unbound staging metadata. The code server
/// binds it to its VM's [`NativeResourceDomain`] and stores the one canonical
/// `Arc`. Resource allocations retain that `Arc` through
/// [`NativeResourceTypeLease`], so purge can remove the callable generation
/// without invalidating already-existing resource handles.
///
/// Rustler compatibility plumbing. DREAM-native code should use
/// [`crate::Resource<T>`] and [`crate::ResourceRef`] instead.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct NativeResourceSet {
    by_name: HashMap<&'static str, NativeResourceRegistration>,
    active_by_type: HashMap<TypeId, &'static str>,
    domain: Option<Arc<NativeResourceDomain>>,
    module: Option<&'static str>,
}

impl NativeResourceSet {
    /// Number of resource types registered by this generation.
    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    /// Whether this generation registered no resource types.
    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    /// Whether this generation owns `name`.
    pub fn contains_name(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    /// Rust identity registered under `name`, when present.
    pub fn type_id_for_name(&self, name: &str) -> Option<TypeId> {
        self.by_name.get(name).copied().map(|entry| entry.type_id())
    }

    /// Registration name selected by the last successful registration of `type_id`.
    ///
    /// Rustler's registration map is keyed by `TypeId`; registering one Rust
    /// type under another name replaces the type's allocation target. DREAM
    /// records that order inside this generation instead of a process-global
    /// map.
    pub fn active_name_for_type_id(&self, type_id: TypeId) -> Option<&'static str> {
        self.active_by_type.get(&type_id).copied()
    }

    /// Whether this set has been committed into a VM resource domain.
    pub fn is_bound(&self) -> bool {
        self.domain.is_some()
    }

    /// Whether two committed generations belong to the same VM.
    ///
    /// Different generations in one VM compare true; independently created
    /// VMs compare false even if they link the same Rust type and module name.
    pub fn same_domain(&self, other: &Self) -> bool {
        match (&self.domain, &other.domain) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            _ => false,
        }
    }

    pub(crate) fn domain(&self) -> &Arc<NativeResourceDomain> {
        self.domain
            .as_ref()
            .expect("a loaded resource set is bound to one VM domain")
    }

    /// Bind staged metadata to the exact VM that committed it.
    ///
    /// Called once by the code server at successful load finalization. An
    /// already-bound set indicates an ownership bug and fails loudly.
    #[doc(hidden)]
    pub fn bind_to_domain(
        mut self,
        domain: Arc<NativeResourceDomain>,
        module: &'static str,
    ) -> Self {
        assert!(
            self.domain.is_none() && self.module.is_none(),
            "native resource set cannot be committed into more than one VM domain"
        );
        self.domain = Some(domain);
        self.module = Some(module);
        self
    }

    /// Enter every type in this VM-bound set into its VM's searchable table.
    ///
    /// CREATE preflights the complete set under one lock, so a conflict cannot
    /// publish a prefix. Reopening the exact set is idempotent. The table stores
    /// only weak owners: code-server generation bindings, leases, and
    /// allocations decide lifetime.
    #[doc(hidden)]
    pub fn open_resource_types(
        self: &Arc<Self>,
        mode: NativeResourceOpenMode,
    ) -> Result<(), NativeResourceOpenError> {
        let module = self.ensure_supported_open_mode(mode)?;
        let domain = self
            .domain
            .as_ref()
            .expect("only a VM-bound native resource set can open types");
        let mut searchable = domain
            .searchable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        searchable.retain(|_, owner| owner.strong_count() != 0);

        let names = self.check_create_conflicts(module, &searchable)?;
        let owner = Arc::downgrade(self);
        for name in names {
            searchable.insert((module, name), Weak::clone(&owner));
        }
        Ok(())
    }

    /// Validate CREATE without making a pending generation searchable.
    #[doc(hidden)]
    pub fn preflight_resource_types(
        self: &Arc<Self>,
        mode: NativeResourceOpenMode,
    ) -> Result<(), NativeResourceOpenError> {
        let module = self.ensure_supported_open_mode(mode)?;
        let domain = self
            .domain
            .as_ref()
            .expect("only a VM-bound native resource set can open types");
        let mut searchable = domain
            .searchable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        searchable.retain(|_, owner| owner.strong_count() != 0);
        self.check_create_conflicts(module, &searchable)?;
        Ok(())
    }

    fn ensure_supported_open_mode(
        &self,
        mode: NativeResourceOpenMode,
    ) -> Result<&'static str, NativeResourceOpenError> {
        let module = self
            .module
            .expect("only a VM-bound native resource set can open types");
        if mode == NativeResourceOpenMode::Takeover {
            Err(NativeResourceOpenError::UnsupportedTakeover { module })
        } else {
            Ok(module)
        }
    }

    fn check_create_conflicts(
        self: &Arc<Self>,
        module: &'static str,
        searchable: &HashMap<(&'static str, &'static str), Weak<NativeResourceSet>>,
    ) -> Result<Vec<&'static str>, NativeResourceOpenError> {
        let mut names: Vec<_> = self.by_name.keys().copied().collect();
        names.sort_unstable();
        for name in &names {
            if let Some(existing) = searchable.get(&(module, *name))
                && !std::ptr::eq(existing.as_ptr(), Arc::as_ptr(self))
            {
                return Err(NativeResourceOpenError::AlreadyExists { module, name });
            }
        }
        Ok(names)
    }

    /// Remove this generation's types from the VM's searchable table.
    ///
    /// This models OTP purge, not final allocation release. Existing leases and
    /// allocations keep this exact detached set alive, but a later CREATE may
    /// install a distinct same-key type immediately after unlink.
    #[doc(hidden)]
    pub fn unlink_resource_types(self: &Arc<Self>) {
        let (Some(domain), Some(module)) = (&self.domain, self.module) else {
            return;
        };
        let owner = Arc::as_ptr(self);
        let mut searchable = domain
            .searchable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        searchable.retain(|(entry_module, name), existing| {
            !(*entry_module == module
                && self.by_name.contains_key(name)
                && std::ptr::eq(existing.as_ptr(), owner))
                && existing.strong_count() != 0
        });
    }

    /// Whether this exact generation remains searchable for `name`.
    #[doc(hidden)]
    pub fn is_resource_type_searchable(self: &Arc<Self>, name: &str) -> bool {
        let (Some(domain), Some(module)) = (&self.domain, self.module) else {
            return false;
        };
        let searchable = domain
            .searchable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        searchable
            .get(&(module, name))
            .is_some_and(|owner| std::ptr::eq(owner.as_ptr(), Arc::as_ptr(self)))
    }

    /// Retain the active registration for `type_id` and this exact generation.
    ///
    /// Uncommitted staging sets cannot mint leases. The returned value is the
    /// future allocation/codec identity: exact type decoding compares leases,
    /// while encoding compares their VM domains.
    pub fn lease_for_type_id(self: &Arc<Self>, type_id: TypeId) -> Option<NativeResourceTypeLease> {
        self.domain.as_ref()?;
        let name = self.active_name_for_type_id(type_id)?;
        let registration = self.by_name.get(name).copied()?;
        debug_assert_eq!(registration.type_id(), type_id);
        Some(NativeResourceTypeLease {
            owner: Arc::clone(self),
            registration,
        })
    }

    /// Typed form of [`Self::lease_for_type_id`].
    pub fn lease_for<T: Send + Sync + 'static>(
        self: &Arc<Self>,
    ) -> Option<NativeResourceTypeLease> {
        self.lease_for_type_id(TypeId::of::<T>())
    }
}

/// Owned identity of one active resource type in one committed generation.
///
/// Cloning a lease retains only bounded registration metadata. It deliberately
/// does not retain executable module code; DREAM links native implementations
/// statically, while the exact generation set remains sufficient to reject a
/// term decoded through another generation.
///
/// Rustler compatibility identity. DREAM-native resources use
/// [`crate::Resource<T>`] and [`crate::ResourceRef`].
#[doc(hidden)]
#[derive(Clone)]
pub struct NativeResourceTypeLease {
    owner: Arc<NativeResourceSet>,
    registration: NativeResourceRegistration,
}

impl NativeResourceTypeLease {
    /// Registered resource name selected for this Rust type.
    pub fn name(&self) -> &'static str {
        self.registration.name()
    }

    /// Rust identity represented by this lease.
    pub fn type_id(&self) -> TypeId {
        self.registration.type_id()
    }

    /// Whether `other` is the exact resource type in the exact generation.
    pub fn same_type(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.owner, &other.owner)
            && self.registration.name() == other.registration.name()
            && self.registration.type_id() == other.registration.type_id()
    }

    /// Whether `other` belongs to the same VM, independent of generation.
    pub fn same_domain(&self, other: &Self) -> bool {
        self.owner.same_domain(&other.owner)
    }

    /// Whether this type lease belongs to the committed `set`'s VM.
    pub fn belongs_to_domain(&self, set: &NativeResourceSet) -> bool {
        self.owner.same_domain(set)
    }

    /// VM domain that owns this exact generation.
    pub(crate) fn domain(&self) -> &Arc<NativeResourceDomain> {
        self.owner
            .domain
            .as_ref()
            .expect("a resource lease always retains a committed VM domain")
    }

    /// Exact generation retained by this lease.
    #[doc(hidden)]
    pub fn resource_set(&self) -> &Arc<NativeResourceSet> {
        &self.owner
    }

    /// BEAM module owning the retained exact generation.
    #[doc(hidden)]
    pub fn module(&self) -> &'static str {
        self.owner
            .module
            .expect("a resource lease always retains a committed module")
    }

    pub(crate) fn requires_finalization(&self) -> bool {
        self.registration.has_custom_destructor() || self.registration.needs_drop()
    }

    pub(crate) fn has_custom_destructor(&self) -> bool {
        self.registration.has_custom_destructor()
    }

    pub(crate) fn down_callback(&self) -> Option<NativeResourceDown> {
        self.registration.down_callback()
    }
}

impl std::fmt::Debug for NativeResourceTypeLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeResourceTypeLease")
            .field("name", &self.name())
            .field("type_id", &self.type_id())
            .finish_non_exhaustive()
    }
}

/// Staging area for one Rustler module-generation load attempt.
///
/// Public only for the cross-crate load adapter. DREAM-native code should use
/// [`crate::Resource<T>`] rather than run this compatibility transaction.
#[doc(hidden)]
#[derive(Debug)]
pub struct NativeResourceTransaction {
    module: &'static str,
    native_impl: &'static str,
    staged: NativeResourceSet,
}

impl NativeResourceTransaction {
    /// Begin an empty transaction for one exact linked module owner.
    pub fn new(module: &'static str, native_impl: &'static str) -> Self {
        Self {
            module,
            native_impl,
            staged: NativeResourceSet::default(),
        }
    }

    /// Stage all auto declarations owned by this module and linked crate.
    ///
    /// # Errors
    ///
    /// Propagates the first failure from [`Self::register`], leaving the
    /// declarations staged before it in place. A transaction that fails is
    /// abandoned rather than committed, so the partial staging is never
    /// observable through a bound resource set.
    pub fn register_collected(&mut self) -> Result<(), NativeResourceRegistrationError> {
        let module = self.module;
        let native_impl = self.native_impl;
        for declaration in inventory::iter::<NativeResourceDeclaration>()
            .filter(|entry| entry.module == module && entry.native_impl == native_impl)
        {
            self.register(declaration.registration)?;
        }
        Ok(())
    }

    /// Stage one manual registration in this attempt.
    ///
    /// # Errors
    ///
    /// - `DuplicateName`: another Rust type in this generation already claimed
    ///   the name. Repeating a name for the same Rust type is not an error; it
    ///   reselects that registration, matching Rustler's `TypeId`-keyed map.
    /// - `TooManyTypes`: the generation reached its hard bound on distinct
    ///   registration names.
    pub fn register(
        &mut self,
        registration: NativeResourceRegistration,
    ) -> Result<(), NativeResourceRegistrationError> {
        let name = registration.name();
        if let Some(existing) = self.staged.by_name.get(name).copied() {
            return if existing.type_id() == registration.type_id() {
                // Repeating an earlier name after registering the same Rust
                // type under another name selects this registration again.
                self.staged
                    .active_by_type
                    .insert(registration.type_id(), name);
                Ok(())
            } else {
                Err(NativeResourceRegistrationError::DuplicateName { name })
            };
        }
        if self.staged.len() == MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION {
            return Err(NativeResourceRegistrationError::TooManyTypes {
                limit: MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION,
            });
        }
        self.staged.by_name.insert(name, registration);
        self.staged
            .active_by_type
            .insert(registration.type_id(), name);
        Ok(())
    }

    /// Finish local staging. Publishing remains the code server's responsibility.
    pub fn finish(self) -> NativeResourceSet {
        self.staged
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct First;
    struct Second;

    #[test]
    fn native_monitor_target_keys_reject_same_visible_foreign_and_external_pids() {
        let local_vm = dreamvm_term::VmIdentityDomain::new();
        let foreign_vm = dreamvm_term::VmIdentityDomain::new();
        let local_domain = dreamvm_bif_traits::LocalPidDomain::from_vm_domain(local_vm.clone());
        let local = local_vm.mint_pid(17, 0).expect("local pid");
        let foreign = foreign_vm.mint_pid(17, 0).expect("foreign pid");
        let external = dreamvm_term::Pid::external(local.to_erly());

        assert_eq!(
            LocalNativeResourcePid::from_pid(&local, &local_domain),
            Some(LocalNativeResourcePid { id: 17, serial: 0 })
        );
        assert_eq!(
            LocalNativeResourcePid::from_pid(&foreign, &local_domain),
            None
        );
        assert_eq!(
            LocalNativeResourcePid::from_pid(&external, &local_domain),
            None
        );
    }

    fn bound_set<T: Send + Sync + 'static>(
        domain: &Arc<NativeResourceDomain>,
        module: &'static str,
        name: &'static str,
    ) -> Arc<NativeResourceSet> {
        let mut transaction = NativeResourceTransaction::new(module, "crate");
        transaction
            .register(NativeResourceRegistration::new::<T>().with_name(name))
            .unwrap();
        Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(domain), module),
        )
    }

    inventory::submit! {
        NativeResourceDeclaration {
            module: "native_registration_test",
            native_impl: "dreamvm-resources",
            registration: NativeResourceRegistration::new::<First>(),
        }
    }

    #[test]
    fn collected_declarations_are_filtered_by_both_owner_keys() {
        let mut owned =
            NativeResourceTransaction::new("native_registration_test", "dreamvm-resources");
        owned.register_collected().unwrap();
        let owned = owned.finish();
        assert_eq!(owned.len(), 1);
        assert_eq!(
            owned.type_id_for_name(std::any::type_name::<First>()),
            Some(TypeId::of::<First>())
        );

        let mut foreign =
            NativeResourceTransaction::new("native_registration_test", "different-native-crate");
        foreign.register_collected().unwrap();
        assert!(foreign.finish().is_empty());
    }

    #[test]
    fn duplicate_names_abort_only_the_local_transaction() {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("shared"))
            .unwrap();
        assert_eq!(
            transaction.register(NativeResourceRegistration::new::<Second>().with_name("shared")),
            Err(NativeResourceRegistrationError::DuplicateName { name: "shared" })
        );

        let mut independent = NativeResourceTransaction::new("module", "crate");
        independent
            .register(NativeResourceRegistration::new::<Second>().with_name("shared"))
            .unwrap();
        assert_eq!(
            independent.finish().type_id_for_name("shared"),
            Some(TypeId::of::<Second>())
        );
    }

    #[test]
    fn exact_repeated_registration_is_idempotent() {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        let registration = NativeResourceRegistration::new::<First>().with_name("shared");
        transaction.register(registration).unwrap();
        transaction.register(registration).unwrap();
        assert_eq!(transaction.finish().len(), 1);
    }

    #[test]
    fn registration_order_selects_the_active_name_for_each_type() {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("first-name"))
            .unwrap();
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("second-name"))
            .unwrap();

        let staged = transaction.finish();
        assert_eq!(
            staged.active_name_for_type_id(TypeId::of::<First>()),
            Some("second-name")
        );

        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("first-name"))
            .unwrap();
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("second-name"))
            .unwrap();
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("first-name"))
            .unwrap();
        assert_eq!(
            transaction
                .finish()
                .active_name_for_type_id(TypeId::of::<First>()),
            Some("first-name"),
            "an idempotent repeat still becomes the TypeId's last registration"
        );
    }

    #[test]
    fn destructor_and_down_callback_registration_are_admitted() {
        fn destructor(
            value: Box<dyn Any + Send>,
            _env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
            _lease: NativeResourceTypeLease,
        ) {
            drop(value);
        }
        fn down(
            _value: &dyn Any,
            _env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
            _lease: NativeResourceTypeLease,
            _pid: dreamvm_term::Pid,
            _pid_domain: dreamvm_bif_traits::LocalPidDomain,
            _monitor: NativeResourceMonitor,
        ) {
        }

        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(
                NativeResourceRegistration::new::<First>()
                    .with_name("callback-resource")
                    .with_destructor(Some(destructor)),
            )
            .expect("scheduler-owned custom destructors are supported");
        assert_eq!(
            transaction.finish().type_id_for_name("callback-resource"),
            Some(TypeId::of::<First>())
        );

        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(
                NativeResourceRegistration::new::<First>()
                    .with_name("down-resource")
                    .with_down_callback(Some(down)),
            )
            .expect("scheduler-owned process-down callbacks are supported");
        assert_eq!(
            transaction.finish().type_id_for_name("down-resource"),
            Some(TypeId::of::<First>())
        );
    }

    #[test]
    fn committed_leases_distinguish_generation_and_vm_identity() {
        fn committed_set(
            domain: &Arc<NativeResourceDomain>,
            name: &'static str,
        ) -> Arc<NativeResourceSet> {
            let mut transaction = NativeResourceTransaction::new("module", "crate");
            transaction
                .register(NativeResourceRegistration::new::<First>().with_name(name))
                .unwrap();
            Arc::new(
                transaction
                    .finish()
                    .bind_to_domain(Arc::clone(domain), "module"),
            )
        }

        let first_vm = Arc::new(NativeResourceDomain::new());
        let second_vm = Arc::new(NativeResourceDomain::new());
        let first_generation = committed_set(&first_vm, "shared");
        let second_generation = committed_set(&first_vm, "shared");
        let foreign_generation = committed_set(&second_vm, "shared");

        let first = first_generation.lease_for::<First>().unwrap();
        let first_again = first_generation.lease_for::<First>().unwrap();
        let second = second_generation.lease_for::<First>().unwrap();
        let foreign = foreign_generation.lease_for::<First>().unwrap();

        assert!(first.same_type(&first_again));
        assert!(!first.same_type(&second));
        assert!(first.same_domain(&second));
        assert!(!first.same_domain(&foreign));
        assert!(first.belongs_to_domain(&second_generation));
        assert!(!first.belongs_to_domain(&foreign_generation));
    }

    #[test]
    fn uncommitted_staging_metadata_cannot_mint_a_type_lease() {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>())
            .unwrap();
        let staged = Arc::new(transaction.finish());

        assert!(!staged.is_bound());
        assert!(staged.lease_for::<First>().is_none());
    }

    #[test]
    fn a_type_lease_retains_generation_metadata_after_registry_purge() {
        let domain = Arc::new(NativeResourceDomain::new());
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("retained"))
            .unwrap();
        let generation = Arc::new(transaction.finish().bind_to_domain(domain, "module"));
        let weak_generation = Arc::downgrade(&generation);
        let lease = generation.lease_for::<First>().unwrap();

        drop(generation);
        assert!(weak_generation.upgrade().is_some());
        assert_eq!(lease.name(), "retained");
        drop(lease);
        assert!(weak_generation.upgrade().is_none());
    }

    #[test]
    fn create_is_scoped_by_vm_module_and_registered_name() {
        let first_vm = Arc::new(NativeResourceDomain::new());
        let second_vm = Arc::new(NativeResourceDomain::new());
        let first = bound_set::<First>(&first_vm, "module", "shared");
        first
            .open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();
        first
            .open_resource_types(NativeResourceOpenMode::Create)
            .expect("reopening the exact owner is idempotent");

        let conflicting = bound_set::<Second>(&first_vm, "module", "shared");
        assert_eq!(
            conflicting.open_resource_types(NativeResourceOpenMode::Create),
            Err(NativeResourceOpenError::AlreadyExists {
                module: "module",
                name: "shared"
            })
        );
        assert!(!conflicting.is_resource_type_searchable("shared"));

        let other_module = bound_set::<Second>(&first_vm, "other-module", "shared");
        other_module
            .open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();
        let other_vm = bound_set::<Second>(&second_vm, "module", "shared");
        other_vm
            .open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();
    }

    #[test]
    fn create_conflict_cannot_publish_a_prefix_of_the_candidate_set() {
        let domain = Arc::new(NativeResourceDomain::new());
        let existing = bound_set::<Second>(&domain, "module", "z-conflict");
        existing
            .open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();

        let mut transaction = NativeResourceTransaction::new("module", "crate");
        transaction
            .register(NativeResourceRegistration::new::<First>().with_name("a-free"))
            .unwrap();
        transaction
            .register(NativeResourceRegistration::new::<Second>().with_name("z-conflict"))
            .unwrap();
        let candidate = Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(&domain), "module"),
        );

        assert_eq!(
            candidate.open_resource_types(NativeResourceOpenMode::Create),
            Err(NativeResourceOpenError::AlreadyExists {
                module: "module",
                name: "z-conflict"
            })
        );
        assert!(!candidate.is_resource_type_searchable("a-free"));
    }

    #[test]
    fn purge_unlinks_searchability_while_old_lease_retains_exact_identity() {
        let domain = Arc::new(NativeResourceDomain::new());
        let old = bound_set::<First>(&domain, "module", "shared");
        old.open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();
        let old_lease = old.lease_for::<First>().unwrap();

        let replacement = bound_set::<First>(&domain, "module", "shared");
        assert!(matches!(
            replacement.open_resource_types(NativeResourceOpenMode::Create),
            Err(NativeResourceOpenError::AlreadyExists { .. })
        ));

        old.unlink_resource_types();
        assert!(!old.is_resource_type_searchable("shared"));
        replacement
            .open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();
        let replacement_lease = replacement.lease_for::<First>().unwrap();
        assert!(!old_lease.same_type(&replacement_lease));
        assert!(old_lease.same_domain(&replacement_lease));
        assert_eq!(old_lease.name(), "shared");
    }

    #[test]
    fn searchable_table_does_not_retain_an_abandoned_owner() {
        let domain = Arc::new(NativeResourceDomain::new());
        let abandoned = bound_set::<First>(&domain, "module", "shared");
        let weak = Arc::downgrade(&abandoned);
        abandoned
            .open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();
        drop(abandoned);
        assert!(weak.upgrade().is_none());

        let replacement = bound_set::<Second>(&domain, "module", "shared");
        replacement
            .open_resource_types(NativeResourceOpenMode::Create)
            .expect("a dead weak owner cannot block CREATE");
    }

    #[test]
    fn takeover_is_loudly_unsupported_without_registry_mutation() {
        let domain = Arc::new(NativeResourceDomain::new());
        let candidate = bound_set::<First>(&domain, "module", "shared");

        assert_eq!(
            candidate.open_resource_types(NativeResourceOpenMode::Takeover),
            Err(NativeResourceOpenError::UnsupportedTakeover { module: "module" })
        );
        assert!(!candidate.is_resource_type_searchable("shared"));
    }

    #[test]
    fn registration_count_has_a_hard_generation_bound() {
        let mut transaction = NativeResourceTransaction::new("module", "crate");
        for index in 0..MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION {
            let name: &'static str = Box::leak(format!("resource-{index}").into_boxed_str());
            transaction
                .register(NativeResourceRegistration::new::<First>().with_name(name))
                .unwrap();
        }
        assert_eq!(
            transaction.register(
                NativeResourceRegistration::new::<First>().with_name("one-resource-too-many")
            ),
            Err(NativeResourceRegistrationError::TooManyTypes {
                limit: MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION,
            })
        );
    }

    #[test]
    fn finalizer_capacity_is_reserved_before_allocation_becomes_observable() {
        let domain = Arc::new(NativeResourceDomain::new());
        let _scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
        domain.finalizers.lock().unwrap().reservations = MAX_PENDING_NATIVE_RESOURCE_FINALIZERS;
        assert!(matches!(
            domain.reserve_finalizer(false),
            Err(NativeResourceFinalizerAdmissionError::Capacity)
        ));

        // Private permits normally travel into allocations and are released
        // only after their jobs run. This unit test exercises admission
        // directly, so restore the count before teardown.
        domain.finalizers.lock().unwrap().reservations = 0;
    }
}

#[cfg(all(test, target_os = "linux", not(loom)))]
#[path = "native_monitor_cohort_perf.rs"]
mod cohort_perf;

//! VM-local runtime state for linked native resource types.
//!
//! The domain owns the magic-reference table, the finalizer queue, process
//! monitors, and scheduler leases. Declarations, transactions, and resource
//! sets live in [`crate::native_registration`].

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::native_registration::*;
use crate::native_resource::{
    ErasedNativeResource, NativeResourceAllocationKey, NativeResourceDownJob,
};
use crate::resource_registry::LocalPidKey;

const RETAINED_NATIVE_RESOURCE_FINALIZER_CAPACITY: usize = 1_024;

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
    pub(crate) searchable: Mutex<HashMap<(&'static str, &'static str), Weak<NativeResourceSet>>>,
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
        let recovery = Arc::downgrade(self);
        identity_domain.bind_magic_reference_recovery(recovery);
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
        let target_key = local_native_resource_pid(pid, &bound_domain)?;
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
            .and_then(|domain| local_native_resource_pid(pid, domain))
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
    // Both indexes append checked monotone serials under this mutex.
    // Removing tokens preserves their order for allocation-free cohort searches.
    by_target: HashMap<LocalPidKey, Vec<NativeResourceMonitor>>,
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
    target_key: LocalPidKey,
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
    target: LocalPidKey,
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
    target: LocalPidKey,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_monitor_target_keys_reject_same_visible_foreign_and_external_pids() {
        let local_vm = dreamvm_term::VmIdentityDomain::new();
        let foreign_vm = dreamvm_term::VmIdentityDomain::new();
        let local_domain = dreamvm_bif_traits::LocalPidDomain::from_vm_domain(local_vm.clone());
        let local = local_vm.mint_pid(17, 0).expect("local pid");
        let foreign = foreign_vm.mint_pid(17, 0).expect("foreign pid");
        let external = dreamvm_term::Pid::external(local.to_erly());

        assert_eq!(
            local_native_resource_pid(&local, &local_domain),
            Some(LocalPidKey::new(17, 0))
        );
        assert_eq!(local_native_resource_pid(&foreign, &local_domain), None);
        assert_eq!(local_native_resource_pid(&external, &local_domain), None);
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

//! Per-VM owner-down registry for NIF resources.
//!
//! Maps an owning process's [`Pid`] to the [`OnOwnerDown`](crate::OnOwnerDown)
//! resources it created, so the scheduler can fire each resource's owner-down
//! hook when that process exits. This is the generic analog of
//! `close_owned_sockets_for_owner`, which special-cases sockets.
//!
//! ## Weak, not strong
//!
//! The registry holds `Weak<dyn OwnerDownHook>`, never a strong handle. A
//! strong clone would pin the resource against GC. Each resource keeps a small
//! registration token that removes its weak entry when the resource closes or
//! its last handle disappears. The token also holds the registry weakly, so a
//! resource cannot retain the VM that created it. A dead weak encountered in a
//! race with owner-down dispatch is harmless and is skipped.
//!
//! ## Owner capabilities
//!
//! [`ResourceOwner`] binds a pid to the registry of the VM that owns it. Native
//! code can capture the current owner while a BEAM process is executing, then
//! move that capability into async work without relying on thread-local state.
//! The registry reference is weak, so the capability cannot keep a stopped VM
//! alive. Process exit revokes the capability under the registration lock.
//!
//! Sans-IO: `Mutex`, `HashMap`, and `Weak` only. No async, no Tokio.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use dreamvm_term::{Pid, VmIdentityDomain};

/// The identity of a process local to one VM: its pid id and serial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct LocalPidKey {
    id: u32,
    serial: u32,
}

impl LocalPidKey {
    pub(crate) const fn new(id: u32, serial: u32) -> Self {
        Self { id, serial }
    }

    fn from_pid(pid: &Pid, domain: &VmIdentityDomain) -> Option<Self> {
        let (id, serial) = pid.local_parts(domain)?;
        Some(Self::new(id, serial))
    }
}

/// Type-erased owner-down hook. Implemented for `ResourceInner<T>` where
/// `T: OnOwnerDown` (in `resource.rs`, which can see the inner value). The
/// registry stores `Weak<dyn OwnerDownHook>` so it can fire the hook without
/// naming the concrete resource type.
pub(crate) trait OwnerDownHook: Send + Sync {
    /// Run the resource's owner-down hook for `owner`, if the resource is still
    /// live and open. Panics are caught by the resource implementation; the
    /// registry provides once-per-owner dispatch.
    fn fire_owner_down(&self, owner: &Pid);
}

/// Per-VM registry of owner-down-tracked resources, keyed by owning pid.
pub struct ResourceOwnerRegistry {
    identity_domain: VmIdentityDomain,
    state: Mutex<RegistryState>,
}

#[derive(Default)]
struct RegistryState {
    by_owner: HashMap<LocalPidKey, HashMap<usize, Weak<dyn OwnerDownHook>>>,
    owner_by_hook: HashMap<usize, LocalPidKey>,
    leases: HashMap<LocalPidKey, Weak<OwnerLease>>,
}

struct OwnerLease {
    active: AtomicBool,
}

impl ResourceOwnerRegistry {
    /// Create an empty registry in an established VM identity domain.
    ///
    /// The domain is mandatory because every owner capability must be minted
    /// by the VM whose exit sweep drives this registry.
    pub fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            state: Mutex::new(RegistryState::default()),
        }
    }

    fn owner(self: &Arc<Self>, owner: Pid) -> Result<ResourceOwner, ResourceOwnerError> {
        let key = LocalPidKey::from_pid(&owner, &self.identity_domain)
            .ok_or(ResourceOwnerError::ForeignOwner)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let lease = state
            .leases
            .get(&key)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let lease = Arc::new(OwnerLease {
                    active: AtomicBool::new(true),
                });
                state.leases.insert(key, Arc::downgrade(&lease));
                lease
            });
        Ok(ResourceOwner {
            pid: owner,
            key,
            registry: Arc::downgrade(self),
            lease: Some(lease),
        })
    }

    /// Mint a process owner after the scheduler has proved that `owner` is
    /// live in this registry's VM.
    ///
    /// This is runtime assembly plumbing. Application code receives the
    /// resulting capability from its process context and never handles the
    /// registry directly. The caller must perform the liveness check while it
    /// owns the resident liveness authority; minting after the exit sweep could otherwise
    /// create a fresh lease behind cleanup.
    #[doc(hidden)]
    pub fn capture_live_process(
        self: &Arc<Self>,
        owner: Pid,
    ) -> Result<ResourceOwner, ResourceOwnerError> {
        self.owner(owner)
    }

    pub(crate) fn register_resource(
        self: &Arc<Self>,
        owner: &ResourceOwner,
        hook: Weak<dyn OwnerDownHook>,
    ) -> Result<OwnerRegistration, ResourceOwnerError> {
        let identity = hook.as_ptr() as *const () as usize;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !owner.lease().active.load(Ordering::Acquire) {
            return Err(ResourceOwnerError::OwnerExited);
        }
        self.register_locked(&mut state, owner.key, identity, hook);
        Ok(OwnerRegistration {
            registry: Arc::downgrade(self),
            identity,
            owner: owner.key,
            lease: Arc::clone(owner.lease()),
        })
    }

    fn register_locked(
        &self,
        state: &mut RegistryState,
        owner: LocalPidKey,
        identity: usize,
        hook: Weak<dyn OwnerDownHook>,
    ) {
        // The data address identifies the Arc allocation across repeated trait
        // object coercions. The stored Weak keeps that allocation's control
        // block alive, so the address cannot be reused before the entry leaves
        // the registry.
        if let Some(previous_owner) = state.owner_by_hook.insert(identity, owner) {
            let remove_previous_bucket =
                state
                    .by_owner
                    .get_mut(&previous_owner)
                    .is_some_and(|hooks| {
                        hooks.remove(&identity);
                        hooks.is_empty()
                    });
            if remove_previous_bucket {
                state.by_owner.remove(&previous_owner);
            }
        }

        state
            .by_owner
            .entry(owner)
            .or_default()
            .insert(identity, hook);
    }

    fn unregister(&self, identity: usize, lease_owner: LocalPidKey, lease: Arc<OwnerLease>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(owner) = state.owner_by_hook.remove(&identity) {
            let remove_owner = state.by_owner.get_mut(&owner).is_some_and(|hooks| {
                hooks.remove(&identity);
                hooks.is_empty()
            });
            if remove_owner {
                state.by_owner.remove(&owner);
            }
        }
        // Owner exit may already have removed the hook. Its final registration
        // still retires the lease record while this same state guard is held.
        Self::retire_lease(&mut state, lease_owner, lease);
    }

    fn release_lease(&self, owner: LocalPidKey, lease: Arc<OwnerLease>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::retire_lease(&mut state, owner, lease);
    }

    /// Drop one holder's lease inside the critical section, then forget the
    /// owner's record if that was its last holder. Dropping after the lock is
    /// released would let two final holders each still see the other's count.
    /// A record that now names a newer, live lease is left alone.
    fn retire_lease(state: &mut RegistryState, owner: LocalPidKey, lease: Arc<OwnerLease>) {
        drop(lease);
        if state
            .leases
            .get(&owner)
            .is_some_and(|stored| stored.strong_count() == 0)
        {
            state.leases.remove(&owner);
        }
    }

    /// Fire every owner-down hook registered for `owner`, then forget them.
    /// Returns the number of hooks that actually fired (live + upgradeable).
    ///
    /// Dead weaks from a concurrent final drop are skipped. Called from the
    /// scheduler exit sweep before the GC force-close. Draining the entry makes
    /// the fire idempotent per owner: a second exit-sweep pass for the same pid
    /// finds nothing.
    pub fn fire_owner_down(&self, owner: &Pid) -> usize {
        let Some(key) = LocalPidKey::from_pid(owner, &self.identity_domain) else {
            return 0;
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(lease) = state.leases.get(&key).and_then(Weak::upgrade) {
            lease.active.store(false, Ordering::Release);
        }
        let Some(hooks) = state.by_owner.remove(&key) else {
            return 0;
        };
        for identity in hooks.keys() {
            state.owner_by_hook.remove(identity);
        }
        drop(state);
        let mut fired = 0;
        for weak in hooks.into_values() {
            if let Some(strong) = weak.upgrade() {
                strong.fire_owner_down(owner);
                fired += 1;
            }
        }
        fired
    }

    /// Number of owner entries currently held (test / diagnostic).
    #[doc(hidden)]
    pub fn tracked_owners(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_owner
            .len()
    }

    /// Number of resource hooks currently held (test / diagnostic).
    #[doc(hidden)]
    pub fn tracked_resources(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .owner_by_hook
            .len()
    }
}

/// A revocable process identity bound to the VM that owns it.
///
/// Capture this value in a synchronous BIF or intercepted native call, or
/// borrow it from a native process context, then use it with
/// [`Resource::new_owned`](crate::Resource::new_owned) or
/// [`Resource::track_owner`](crate::Resource::track_owner). Cloning or moving
/// the capability does not retain the VM. The process exit sweep revokes every
/// outstanding clone before draining hooks, so late async registration fails
/// instead of landing behind process cleanup.
#[derive(Clone)]
pub struct ResourceOwner {
    pid: Pid,
    key: LocalPidKey,
    registry: Weak<ResourceOwnerRegistry>,
    /// Always `Some` until `Drop` hands the lease to the registry to retire.
    lease: Option<Arc<OwnerLease>>,
}

impl ResourceOwner {
    fn lease(&self) -> &Arc<OwnerLease> {
        self.lease.as_ref().expect("a live owner holds its lease")
    }

    /// Capture the BEAM process running in the current interpreter slot.
    ///
    /// This method never consults test fallback state. The returned capability
    /// remains tied to this VM when moved to another thread or async task.
    /// Native async, thread, and fiber process homes run outside this ambient
    /// context. Their explicit process contexts expose the same capability.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceOwnerError::NoProcessContext`] outside an active BEAM
    /// process slot.
    pub fn current() -> Result<Self, ResourceOwnerError> {
        CURRENT_CONTEXT.with(|current| {
            let current = current.borrow();
            let context = current
                .as_ref()
                .ok_or(ResourceOwnerError::NoProcessContext)?;
            if !context.pid_active {
                return Err(ResourceOwnerError::NoProcessContext);
            }
            let pid = context
                .cached_pid
                .clone()
                .ok_or(ResourceOwnerError::NoProcessContext)?;
            context.registry.owner(pid)
        })
    }

    /// Return the VM-bound pid represented by this capability.
    pub fn pid(&self) -> Pid {
        self.pid.clone()
    }

    pub(crate) fn registry(&self) -> Result<Arc<ResourceOwnerRegistry>, ResourceOwnerError> {
        self.registry.upgrade().ok_or(ResourceOwnerError::VmStopped)
    }
}

impl Drop for ResourceOwner {
    fn drop(&mut self) {
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        if let Some(lease) = self.lease.take() {
            registry.release_lease(self.key, lease);
        }
    }
}

impl fmt::Debug for ResourceOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceOwner")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

/// Why a resource owner could not be captured or used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceOwnerError {
    /// No BEAM process is running in the current scheduler slot.
    NoProcessContext,
    /// The VM captured by this owner capability has stopped.
    VmStopped,
    /// The owning process exited before the resource could be registered.
    OwnerExited,
    /// The supplied pid was not minted by this registry's VM.
    ForeignOwner,
}

impl fmt::Display for ResourceOwnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoProcessContext => write!(f, "no BEAM process is running in this context"),
            Self::VmStopped => write!(f, "the resource owner's VM has stopped"),
            Self::OwnerExited => write!(f, "the resource owner process has exited"),
            Self::ForeignOwner => write!(f, "the resource owner belongs to another VM"),
        }
    }
}

impl std::error::Error for ResourceOwnerError {}

/// The information a resource needs to remove itself from its VM's registry.
///
/// This deliberately holds a `Weak` registry reference: keeping a resource
/// handle outside its originating VM must not extend that VM's lifetime.
pub(crate) struct OwnerRegistration {
    registry: Weak<ResourceOwnerRegistry>,
    identity: usize,
    owner: LocalPidKey,
    lease: Arc<OwnerLease>,
}

impl OwnerRegistration {
    pub(crate) fn belongs_to(&self, registry: &Arc<ResourceOwnerRegistry>) -> bool {
        std::ptr::eq(self.registry.as_ptr(), Arc::as_ptr(registry))
    }

    pub(crate) fn unregister(self) {
        if let Some(registry) = self.registry.upgrade() {
            registry.unregister(self.identity, self.owner, self.lease);
        }
    }

    pub(crate) fn release_lease(self) {
        if let Some(registry) = self.registry.upgrade() {
            registry.release_lease(self.owner, self.lease);
        }
    }
}

#[derive(Clone)]
struct CurrentOwnerContext {
    registry: Arc<ResourceOwnerRegistry>,
    cached_pid: Option<Pid>,
    pid_active: bool,
}

thread_local! {
    /// The VM registry and active process installed by the scheduler. Keeping
    /// both values in one cell prevents owner capture from combining a pid and
    /// registry installed by different contexts.
    static CURRENT_CONTEXT: RefCell<Option<CurrentOwnerContext>> =
        const { RefCell::new(None) };
}

/// One exact registry and process-attribution snapshot for nested entry.
#[doc(hidden)]
pub struct ResourceOwnerContextSnapshot(Option<CurrentOwnerContext>);

/// Snapshot the installed owner context without lending its internal cell.
#[doc(hidden)]
pub fn snapshot_current_context() -> ResourceOwnerContextSnapshot {
    ResourceOwnerContextSnapshot(CURRENT_CONTEXT.with(|current| {
        current.borrow().as_ref().map(|ctx| CurrentOwnerContext {
            registry: Arc::clone(&ctx.registry),
            cached_pid: if ctx.pid_active {
                ctx.cached_pid.clone()
            } else {
                None
            },
            pid_active: ctx.pid_active,
        })
    }))
}

/// Restore the exact context captured before nested scheduler entry.
#[doc(hidden)]
pub fn restore_current_context(snapshot: ResourceOwnerContextSnapshot) {
    CURRENT_CONTEXT.with(|current| *current.borrow_mut() = snapshot.0);
}

/// Install `registry` as the per-VM owner registry for the running slot. Paired
/// with [`clear_current_registry`]; mirrors `async_bif::set_current_vm_state`.
#[doc(hidden)]
pub fn set_current_registry(registry: Arc<ResourceOwnerRegistry>) {
    CURRENT_CONTEXT.with(|current| {
        *current.borrow_mut() = Some(CurrentOwnerContext {
            registry,
            cached_pid: None,
            pid_active: false,
        });
    });
}

/// Remove the per-VM owner registry from the slot-scoped thread-local.
#[doc(hidden)]
pub fn clear_current_registry() {
    CURRENT_CONTEXT.with(|current| *current.borrow_mut() = None);
}

/// Set the process running in the current VM's scheduler slot.
///
/// The scheduler calls this immediately before dispatch and pairs it with
/// [`clear_current_process`]. Direct scheduler test drivers that do not install
/// VM globals leave owner capture unavailable for that slot.
#[doc(hidden)]
#[inline]
pub fn set_current_process(pid: Pid) {
    CURRENT_CONTEXT.with(|current| {
        let mut current = current.borrow_mut();
        if let Some(context) = current.as_mut() {
            if !context
                .cached_pid
                .as_mut()
                .is_some_and(|existing| existing.rebind_same_origin(&pid))
            {
                context.cached_pid = Some(pid);
            }
            context.pid_active = true;
        }
    });
}

/// Borrowed per-slot process update that rebinds `(id, serial)` in place when
/// the cached `Pid` already belongs to the same VM identity domain.
#[doc(hidden)]
#[inline]
pub fn set_current_process_ref(pid: &Pid) {
    CURRENT_CONTEXT.with(|current| {
        let mut current = current.borrow_mut();
        if let Some(context) = current.as_mut() {
            if !context
                .cached_pid
                .as_mut()
                .is_some_and(|existing| existing.rebind_same_origin(pid))
            {
                context.cached_pid = Some(pid.clone());
            }
            context.pid_active = true;
        }
    });
}

/// Clear the process from the current VM's resource-owner context.
#[doc(hidden)]
#[inline]
pub fn clear_current_process() {
    CURRENT_CONTEXT.with(|current| {
        if let Some(context) = current.borrow_mut().as_mut() {
            context.pid_active = false;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NifResource, OnOwnerDown, Resource};
    use std::sync::atomic::AtomicUsize;

    struct Probe;
    impl NifResource for Probe {
        const RESOURCE_NAME: &'static str = "registry-exit-retirement-probe";
        fn live_count() -> &'static AtomicUsize {
            static COUNT: AtomicUsize = AtomicUsize::new(0);
            &COUNT
        }
    }
    impl OnOwnerDown for Probe {
        fn on_owner_down(&self, _: &Pid) {}
    }

    #[test]
    fn final_resource_after_owner_exit_retires_the_last_lease_record() {
        let vm = VmIdentityDomain::new();
        let registry = Arc::new(ResourceOwnerRegistry::new(vm.clone()));
        let pid = vm.mint_pid(1, 0).unwrap();
        let owner = registry.owner(pid.clone()).unwrap();
        let resource = Resource::new_unregistered(Probe);
        resource.track_owner(&owner).unwrap();
        drop(owner);
        assert_eq!(registry.fire_owner_down(&pid), 1);
        assert_eq!(registry.tracked_resources(), 0);
        // Exit removes the hook first. The still-live resource alone retains
        // its revoked lease until final release, which must retire this record.
        assert_eq!(registry.state.lock().unwrap().leases.len(), 1);
        drop(resource);
        assert!(registry.state.lock().unwrap().leases.is_empty());
    }

    #[test]
    fn final_holder_retires_the_lease_record() {
        let key = LocalPidKey::new(1, 0);
        let mut state = RegistryState::default();
        let lease = Arc::new(OwnerLease {
            active: AtomicBool::new(true),
        });
        state.leases.insert(key, Arc::downgrade(&lease));
        let other = Arc::clone(&lease);

        ResourceOwnerRegistry::retire_lease(&mut state, key, lease);
        assert_eq!(state.leases.len(), 1, "another holder remains");
        ResourceOwnerRegistry::retire_lease(&mut state, key, other);
        assert!(
            state.leases.is_empty(),
            "the final holder removes the record"
        );
    }
}

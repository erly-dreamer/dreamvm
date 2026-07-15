//! Per-VM owner-down registry for NIF resources.
//!
//! Maps an owning process's [`Pid`] to the [`OnOwnerDown`](crate::OnOwnerDown)
//! resources it created, so the scheduler can fire each resource's owner-down
//! hook when that process exits -- the generic analog of
//! `close_owned_sockets_for_owner` (which special-cases sockets).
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
//! ## Install discipline
//!
//! Each `Scheduler` owns one [`ResourceOwnerRegistry`] in an `Arc` and installs
//! it into a slot-scoped thread-local registry every dispatch
//! step, mirroring `async_bif` / `socket_delivery`. Resource *creation* (in a
//! BIF body) registers through the thread-local; the scheduler *fires* through
//! its own `Arc` directly at exit -- both reach the same instance because the
//! scheduler installed that very `Arc`. Off-slot callers (unit tests) fall back
//! to a per-thread instance so they still function in isolation.
//!
//! Sans-IO: `Mutex`, `HashMap`, `Weak` only -- no async, no tokio.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use dreamvm_term::Pid;

/// Type-erased owner-down hook. Implemented for `ResourceInner<T>` where
/// `T: OnOwnerDown` (in `resource.rs`, which can see the inner value). The
/// registry stores `Weak<dyn OwnerDownHook>` so it can fire the hook without
/// naming the concrete resource type.
pub trait OwnerDownHook: Send + Sync {
    /// Run the resource's owner-down hook for `owner`, if the resource is still
    /// live and open. Panics are caught by the resource implementation; the
    /// registry provides once-per-owner dispatch.
    fn fire_owner_down(&self, owner: &Pid);
}

/// Per-VM registry of owner-down-tracked resources, keyed by owning pid.
#[derive(Default)]
pub struct ResourceOwnerRegistry {
    state: Mutex<RegistryState>,
}

#[derive(Default)]
struct RegistryState {
    by_owner: HashMap<Pid, HashMap<usize, Weak<dyn OwnerDownHook>>>,
    owner_by_hook: HashMap<usize, Pid>,
}

impl ResourceOwnerRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Track `hook` under `owner`. Called at resource construction via
    /// [`Resource::new_owned`](crate::Resource::new_owned) /
    /// [`Resource::track_owner`](crate::Resource::track_owner).
    ///
    /// A hook has one current owner. Registering it again removes its previous
    /// registration, whether the owner changed or remained the same.
    pub fn register(&self, owner: Pid, hook: Weak<dyn OwnerDownHook>) {
        // The data address identifies the Arc allocation across repeated trait
        // object coercions. The stored Weak keeps that allocation's control
        // block alive, so the address cannot be reused before the entry leaves
        // the registry.
        let identity = hook.as_ptr() as *const () as usize;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(previous_owner) = state.owner_by_hook.insert(identity, owner.clone()) {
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

    pub(crate) fn register_resource(
        self: &Arc<Self>,
        owner: Pid,
        hook: Weak<dyn OwnerDownHook>,
    ) -> OwnerRegistration {
        let identity = hook.as_ptr() as *const () as usize;
        self.register(owner.clone(), hook);
        OwnerRegistration {
            registry: Arc::downgrade(self),
            identity,
            owner,
        }
    }

    fn unregister(&self, identity: usize) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(owner) = state.owner_by_hook.remove(&identity) else {
            return;
        };
        let remove_owner = state.by_owner.get_mut(&owner).is_some_and(|hooks| {
            hooks.remove(&identity);
            hooks.is_empty()
        });
        if remove_owner {
            state.by_owner.remove(&owner);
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
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(hooks) = state.by_owner.remove(owner) else {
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

    /// Prune dead weaks and drop empty owner entries.
    ///
    /// Normal resource close and drop paths deregister directly. This remains
    /// as defensive housekeeping and is not required on a production hot path.
    pub fn compact(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let RegistryState {
            by_owner,
            owner_by_hook,
        } = &mut *state;
        by_owner.retain(|_, hooks| {
            hooks.retain(|identity, weak| {
                let live = weak.strong_count() > 0;
                if !live {
                    owner_by_hook.remove(identity);
                }
                live
            });
            !hooks.is_empty()
        });
    }

    /// Number of owner entries currently held (test / diagnostic).
    pub fn tracked_owners(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_owner
            .len()
    }

    /// Number of resource hooks currently held (test / diagnostic).
    pub fn tracked_resources(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .owner_by_hook
            .len()
    }
}

/// The information a resource needs to remove itself from its VM's registry.
///
/// This deliberately holds a `Weak` registry reference: keeping a resource
/// handle outside its originating VM must not extend that VM's lifetime.
pub(crate) struct OwnerRegistration {
    registry: Weak<ResourceOwnerRegistry>,
    identity: usize,
    owner: Pid,
}

impl OwnerRegistration {
    pub(crate) fn matches(&self, registry: &Arc<ResourceOwnerRegistry>, owner: &Pid) -> bool {
        self.owner == *owner && self.registry.ptr_eq(&Arc::downgrade(registry))
    }

    pub(crate) fn belongs_to(&self, registry: &Arc<ResourceOwnerRegistry>) -> bool {
        self.registry.ptr_eq(&Arc::downgrade(registry))
    }

    pub(crate) fn unregister(self) {
        if let Some(registry) = self.registry.upgrade() {
            registry.unregister(self.identity);
        }
    }
}

thread_local! {
    /// The per-VM owner registry installed by the Scheduler driving the current
    /// slot. `None` outside a slot; off-slot callers fall back to a per-thread
    /// instance (see [`fallback_registry`]).
    static CURRENT_REGISTRY: RefCell<Option<Arc<ResourceOwnerRegistry>>> =
        const { RefCell::new(None) };
}

/// Install `registry` as the per-VM owner registry for the running slot. Paired
/// with [`clear_current_registry`]; mirrors `async_bif::set_current_vm_state`.
pub fn set_current_registry(registry: Arc<ResourceOwnerRegistry>) {
    CURRENT_REGISTRY.with(|c| *c.borrow_mut() = Some(registry));
}

/// Remove the per-VM owner registry from the slot-scoped thread-local.
pub fn clear_current_registry() {
    CURRENT_REGISTRY.with(|c| *c.borrow_mut() = None);
}

/// The slot-scoped owner registry, if a scheduler slot is active on this thread.
pub fn current_registry() -> Option<Arc<ResourceOwnerRegistry>> {
    CURRENT_REGISTRY.with(|c| c.borrow().clone())
}

/// Per-thread fallback registry for off-slot callers (unit tests that create
/// resources without a Scheduler). Per OS thread so parallel `cargo test`
/// threads do not cross-register.
pub fn fallback_registry() -> Arc<ResourceOwnerRegistry> {
    thread_local! {
        static THREAD_FALLBACK: Arc<ResourceOwnerRegistry> =
            Arc::new(ResourceOwnerRegistry::new());
    }
    THREAD_FALLBACK.with(Arc::clone)
}

/// The slot-scoped registry, or the per-thread fallback when off-slot. The
/// resource-creation registration path uses this.
pub fn current_or_fallback() -> Arc<ResourceOwnerRegistry> {
    current_registry().unwrap_or_else(fallback_registry)
}

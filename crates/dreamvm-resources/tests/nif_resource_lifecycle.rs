//! NIF resource lifecycle: typed downcast, owner-down hooks, poisoned callbacks,
//! panic-safe destruction, and `dreamvm:resource_info` counting.
//!
//! Constructed-input tests over the public `dreamvm-resources` surface -- the
//! Term / VM leg (a resource surviving a real `.beam` round trip) lives in
//! `dreamvm-test/tests/nif_resource.rs`. These exercise the lifecycle mechanics
//! directly so a failure points at the resource substrate, not the VM.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_resources::{
    NifResource, OnOwnerDown, Resource, ResourceError, ResourceOwner, ResourceOwnerError,
    ResourceOwnerRegistry, resource_info_one, resource_registry,
};
use dreamvm_term::{Pid, VmIdentityDomain};

fn pid(n: u32) -> Pid {
    test_domain().mint_pid(n, 0).expect("test pid")
}

fn test_domain() -> &'static VmIdentityDomain {
    static DOMAIN: std::sync::OnceLock<VmIdentityDomain> = std::sync::OnceLock::new();
    DOMAIN.get_or_init(VmIdentityDomain::new)
}

fn owner_for(registry: &Arc<ResourceOwnerRegistry>, pid: Pid) -> ResourceOwner {
    resource_registry::set_current_registry(Arc::clone(registry));
    resource_registry::set_current_process(pid);
    let owner = ResourceOwner::current().expect("installed resource owner context");
    resource_registry::clear_current_registry();
    owner
}

fn owner(registry: &Arc<ResourceOwnerRegistry>, n: u32) -> ResourceOwner {
    owner_for(registry, pid(n))
}

// ---------------------------------------------------------------------------
// Test resource types
// ---------------------------------------------------------------------------

/// A resource that records owner-down firings and whether its `Drop` ran.
struct Widget {
    owner_downs: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
}

impl NifResource for Widget {
    const RESOURCE_NAME: &'static str = "test_widget";
    fn live_count() -> &'static AtomicUsize {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        &COUNT
    }
}

impl OnOwnerDown for Widget {
    fn on_owner_down(&self, _owner: &dreamvm_term::Pid) {
        self.owner_downs.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for Widget {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

/// A distinct type used ONLY by `resource_info_counts_live_instances` + a
/// hand-written inventory registration, so `resource_info_one("count_probe")`
/// resolves. EXCLUSIVITY IS LOAD-BEARING: the counting test asserts absolute
/// deltas against this type's global live counter, and the test harness runs
/// tests in this binary concurrently -- any other test creating a CountProbe
/// races those assertions (the intermittent failure this comment replaces).
/// Need "some resource type" in another test? Add your own probe type.
struct CountProbe;

impl NifResource for CountProbe {
    const RESOURCE_NAME: &'static str = "count_probe";
    fn live_count() -> &'static AtomicUsize {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        &COUNT
    }
}

// Hand-written registration (the shape `#[resource]` generates), so this type
// is enumerable through `resource_info_*`.
dreamvm_resources::inventory::submit! {
    dreamvm_resources::ResourceTypeInfo {
        name: "count_probe",
        live: || dreamvm_resources::load_count(<CountProbe as NifResource>::live_count()),
    }
}

// ---------------------------------------------------------------------------
// A poisoned resource behaves as a dead resource
// ---------------------------------------------------------------------------

#[test]
fn poisoned_resource_access_returns_poisoned_not_torn_state() {
    let res = Resource::new_unregistered(0u64);
    let handle = res.clone();

    // Poison the inner lock: panic while holding the guard inside with_value_mut.
    let poisoned = catch_unwind(AssertUnwindSafe(|| {
        let _ = handle.with_value_mut(|_| panic!("holder panicked mid-mutation"));
    }));
    assert!(poisoned.is_err(), "the closure panic must unwind out");

    // Access is refused with a defined error and never hands back the
    // possibly-torn value.
    assert_eq!(
        res.with_value(|_| ()).unwrap_err(),
        ResourceError::Poisoned,
        "a poisoned resource refuses access with Poisoned"
    );
    assert!(
        res.is_closed(),
        "a poisoned resource is observably closed too"
    );
}

#[test]
fn explicit_close_drops_a_poisoned_value_before_the_last_handle() {
    struct DropProbe(Arc<AtomicUsize>);

    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    let res = Resource::new_unregistered(DropProbe(Arc::clone(&drops)));
    let survivor = res.clone();

    let poisoned = catch_unwind(AssertUnwindSafe(|| {
        let _ = res.with_value_mut(|_| panic!("poison the resource"));
    }));
    assert!(poisoned.is_err());

    res.close();
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "explicit close releases the value even while another handle survives"
    );

    drop(survivor);
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "the final handle does not drop the value twice"
    );
}

// ---------------------------------------------------------------------------
// A panicking T::drop never unwinds into the collector
// ---------------------------------------------------------------------------

struct PanicOnDrop;
impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        panic!("destructor boom");
    }
}

#[test]
fn panicking_drop_is_caught_on_explicit_close() {
    let res = Resource::new_unregistered(PanicOnDrop);
    // force_close drops the value; the panic must be contained. If it
    // escaped, this test would unwind and fail.
    res.close();
}

#[test]
fn panicking_drop_is_caught_on_natural_drop() {
    let res = Resource::new_unregistered(PanicOnDrop);
    // Last handle drops -> ResourceInner::drop -> caught T::drop.
    drop(res);
}

// ---------------------------------------------------------------------------
// Owner-down: fires once, before GC force-close, and follows resource lifetime
// ---------------------------------------------------------------------------

#[test]
fn current_owner_requires_a_process_and_vm_context() {
    resource_registry::clear_current_registry();
    assert!(matches!(
        ResourceOwner::current(),
        Err(ResourceOwnerError::NoProcessContext)
    ));

    let registry = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));
    resource_registry::set_current_registry(Arc::clone(&registry));
    assert!(matches!(
        ResourceOwner::current(),
        Err(ResourceOwnerError::NoProcessContext)
    ));
    resource_registry::set_current_process(pid(40));
    let captured = ResourceOwner::current().expect("complete scheduler context");
    assert_eq!(captured.pid(), pid(40));

    resource_registry::clear_current_process();
    resource_registry::clear_current_registry();
}

#[test]
fn current_owner_cannot_mix_a_pid_with_another_vm_registry() {
    let first_domain = VmIdentityDomain::new();
    let second_domain = VmIdentityDomain::new();
    let first_pid = first_domain.mint_pid(50, 0).expect("first pid");
    let second_pid = second_domain.mint_pid(51, 0).expect("second pid");
    let first = Arc::new(ResourceOwnerRegistry::new(first_domain));
    let second = Arc::new(ResourceOwnerRegistry::new(second_domain));

    resource_registry::set_current_registry(Arc::clone(&first));
    resource_registry::set_current_process(first_pid.clone());
    let first_owner = ResourceOwner::current().unwrap();

    // Installing another VM replaces the whole context and clears its process.
    // A stale pid from the first VM must not survive that switch.
    resource_registry::set_current_registry(Arc::clone(&second));
    assert!(matches!(
        ResourceOwner::current(),
        Err(ResourceOwnerError::NoProcessContext)
    ));
    resource_registry::set_current_process(first_pid);
    assert!(matches!(
        ResourceOwner::current(),
        Err(ResourceOwnerError::ForeignOwner)
    ));
    resource_registry::set_current_process(second_pid);
    let second_owner = ResourceOwner::current().unwrap();

    let first_resource = Resource::new_owned(
        Widget {
            owner_downs: Arc::new(AtomicUsize::new(0)),
            drops: Arc::new(AtomicUsize::new(0)),
        },
        &first_owner,
    )
    .unwrap();
    let second_resource = Resource::new_owned(
        Widget {
            owner_downs: Arc::new(AtomicUsize::new(0)),
            drops: Arc::new(AtomicUsize::new(0)),
        },
        &second_owner,
    )
    .unwrap();

    assert_eq!(first.tracked_resources(), 1);
    assert_eq!(second.tracked_resources(), 1);
    drop((first_resource, second_resource));
    resource_registry::clear_current_registry();
}

#[test]
fn captured_owner_does_not_retain_a_stopped_vm() {
    let registry = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));
    let registry_weak = Arc::downgrade(&registry);
    let captured = owner(&registry, 41);
    drop(registry);

    assert!(registry_weak.upgrade().is_none());
    let result = Resource::new_owned(
        Widget {
            owner_downs: Arc::new(AtomicUsize::new(0)),
            drops: Arc::new(AtomicUsize::new(0)),
        },
        &captured,
    );
    assert!(matches!(result, Err(ResourceOwnerError::VmStopped)));
}

#[test]
fn new_owned_registers_with_the_captured_vm() {
    let registry = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));
    let owner_pid = pid(42);
    let owner = owner_for(&registry, owner_pid.clone());
    let owner_downs = Arc::new(AtomicUsize::new(0));
    let resource = Resource::new_owned(
        Widget {
            owner_downs: Arc::clone(&owner_downs),
            drops: Arc::new(AtomicUsize::new(0)),
        },
        &owner,
    )
    .expect("live owner VM");

    assert_eq!(registry.tracked_resources(), 1);
    assert_eq!(registry.fire_owner_down(&owner_pid), 1);
    assert_eq!(owner_downs.load(Ordering::SeqCst), 1);
    drop(resource);
}

#[test]
fn owner_exit_revokes_a_capability_before_late_registration() {
    let registry = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));
    let owner_pid = pid(43);
    let owner = owner_for(&registry, owner_pid.clone());
    assert_eq!(registry.fire_owner_down(&owner_pid), 0);

    let result = Resource::new_owned(
        Widget {
            owner_downs: Arc::new(AtomicUsize::new(0)),
            drops: Arc::new(AtomicUsize::new(0)),
        },
        &owner,
    );
    assert!(matches!(result, Err(ResourceOwnerError::OwnerExited)));
    assert_eq!(registry.tracked_resources(), 0);
}

#[test]
fn exit_racing_registration_cannot_lose_a_successful_hook() {
    for n in 0..256 {
        let registry = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));
        let owner_pid = pid(1_000 + n);
        let owner = owner_for(&registry, owner_pid.clone());
        let resource = Resource::new(Widget {
            owner_downs: Arc::new(AtomicUsize::new(0)),
            drops: Arc::new(AtomicUsize::new(0)),
        });
        let barrier = Arc::new(std::sync::Barrier::new(3));

        let registration = {
            let resource = resource.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                resource.track_owner(&owner)
            })
        };
        let exit = {
            let registry = Arc::clone(&registry);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                registry.fire_owner_down(&owner_pid)
            })
        };
        barrier.wait();

        let registration = registration.join().unwrap();
        let fired = exit.join().unwrap();
        assert!(
            matches!(
                (registration, fired),
                (Ok(()), 1) | (Err(ResourceOwnerError::OwnerExited), 0)
            ),
            "registration must land before the exit sweep or be rejected"
        );
    }
}

#[test]
fn owner_down_fires_once_before_close_and_is_idempotent() {
    let reg = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));

    let owner_downs = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let res = Resource::new(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::clone(&drops),
    });
    res.track_owner(&owner(&reg, 1)).unwrap();

    // Fire: the hook runs exactly once.
    assert_eq!(
        reg.fire_owner_down(&pid(1)),
        1,
        "one hook fires for the owner"
    );
    assert_eq!(owner_downs.load(Ordering::SeqCst), 1);
    // Ordering: the hook fired BEFORE any force-close -- the value is still live.
    assert!(
        !res.is_closed(),
        "owner-down runs before the GC force-close"
    );
    assert_eq!(drops.load(Ordering::SeqCst), 0, "value not dropped yet");

    // Idempotent per owner: the entry was drained, a second sweep finds nothing.
    assert_eq!(reg.fire_owner_down(&pid(1)), 0);
    assert_eq!(
        owner_downs.load(Ordering::SeqCst),
        1,
        "hook does not re-fire"
    );

    // Now the GC force-close path runs the drop, exactly once.
    res.close();
    assert_eq!(drops.load(Ordering::SeqCst), 1, "T::drop ran once at close");
}

#[test]
fn tracking_the_same_owner_twice_registers_one_hook() {
    let reg = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));

    let owner_downs = Arc::new(AtomicUsize::new(0));
    let res = Resource::new(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::new(AtomicUsize::new(0)),
    });
    let owner = pid(10);
    let capability = owner_for(&reg, owner.clone());
    res.track_owner(&capability).unwrap();
    res.track_owner(&capability).unwrap();

    assert_eq!(reg.tracked_owners(), 1);
    assert_eq!(reg.fire_owner_down(&owner), 1);
    assert_eq!(owner_downs.load(Ordering::SeqCst), 1);
}

#[test]
fn tracking_a_new_owner_replaces_the_old_registration() {
    let reg = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));

    let owner_downs = Arc::new(AtomicUsize::new(0));
    let res = Resource::new(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::new(AtomicUsize::new(0)),
    });
    let old_owner = pid(20);
    let new_owner = pid(21);
    res.track_owner(&owner_for(&reg, old_owner.clone()))
        .unwrap();
    res.track_owner(&owner_for(&reg, new_owner.clone()))
        .unwrap();

    assert_eq!(reg.tracked_owners(), 1);
    assert_eq!(reg.fire_owner_down(&old_owner), 0);
    assert_eq!(owner_downs.load(Ordering::SeqCst), 0);
    assert_eq!(reg.fire_owner_down(&new_owner), 1);
    assert_eq!(owner_downs.load(Ordering::SeqCst), 1);
}

#[test]
fn concurrent_owner_updates_leave_one_registration() {
    let reg = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));
    let owner_downs = Arc::new(AtomicUsize::new(0));
    let res = Resource::new(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::new(AtomicUsize::new(0)),
    });
    let barrier = Arc::new(std::sync::Barrier::new(3));

    let track = |capability: ResourceOwner| {
        let res = res.clone();
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            barrier.wait();
            res.track_owner(&capability).unwrap();
        })
    };
    let first = pid(30);
    let second = pid(31);
    let first_update = track(owner_for(&reg, first.clone()));
    let second_update = track(owner_for(&reg, second.clone()));
    barrier.wait();
    first_update.join().unwrap();
    second_update.join().unwrap();

    assert_eq!(reg.tracked_owners(), 1);
    assert_eq!(
        reg.fire_owner_down(&first) + reg.fire_owner_down(&second),
        1
    );
    assert_eq!(owner_downs.load(Ordering::SeqCst), 1);
}

#[test]
fn dropping_a_resource_deregisters_before_owner_down() {
    let reg = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));

    let owner_downs = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let res = Resource::new(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::clone(&drops),
    });
    res.track_owner(&owner(&reg, 2)).unwrap();

    // Resource is collected while its owner is still alive: its hook leaves
    // both registry indexes immediately.
    drop(res);
    assert_eq!(drops.load(Ordering::SeqCst), 1, "collected normally");
    assert_eq!(reg.tracked_resources(), 0);
    assert_eq!(reg.tracked_owners(), 0);

    // Owner exits later: nothing remains to fire, and the value is not dropped
    // again.
    assert_eq!(reg.fire_owner_down(&pid(2)), 0);
    assert_eq!(owner_downs.load(Ordering::SeqCst), 0);
}

#[test]
fn dropped_resources_do_not_accumulate_under_a_long_lived_owner() {
    let reg = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));
    let owner = pid(22);
    let capability = owner_for(&reg, owner.clone());

    for _ in 0..1_000 {
        let res = Resource::new(Widget {
            owner_downs: Arc::new(AtomicUsize::new(0)),
            drops: Arc::new(AtomicUsize::new(0)),
        });
        res.track_owner(&capability).unwrap();
        drop(res);
        assert_eq!(reg.tracked_resources(), 0);
    }
    assert_eq!(reg.tracked_owners(), 0);
}

#[test]
fn tracking_in_a_new_vm_registry_removes_the_old_vm_registration() {
    let old_domain = VmIdentityDomain::new();
    let new_domain = VmIdentityDomain::new();
    let old_owner = old_domain.mint_pid(23, 0).expect("old owner");
    let new_owner = new_domain.mint_pid(24, 0).expect("new owner");
    let old_reg = Arc::new(ResourceOwnerRegistry::new(old_domain));
    let new_reg = Arc::new(ResourceOwnerRegistry::new(new_domain));
    let owner_downs = Arc::new(AtomicUsize::new(0));
    let res = Resource::new(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::new(AtomicUsize::new(0)),
    });
    res.track_owner(&owner_for(&old_reg, old_owner.clone()))
        .unwrap();
    res.track_owner(&owner_for(&new_reg, new_owner.clone()))
        .unwrap();

    assert_eq!(old_reg.tracked_resources(), 0);
    assert_eq!(old_reg.tracked_owners(), 0);
    assert_eq!(new_reg.tracked_resources(), 1);
    assert_eq!(old_reg.fire_owner_down(&old_owner), 0);
    assert_eq!(new_reg.fire_owner_down(&new_owner), 1);
    assert_eq!(owner_downs.load(Ordering::SeqCst), 1);
}

#[test]
fn a_closed_resource_cannot_acquire_an_owner_registration() {
    let reg = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));
    let res = Resource::new(Widget {
        owner_downs: Arc::new(AtomicUsize::new(0)),
        drops: Arc::new(AtomicUsize::new(0)),
    });
    res.track_owner(&owner(&reg, 25)).unwrap();
    assert_eq!(reg.tracked_resources(), 1);
    let surviving_handle = res.clone();

    res.close();
    assert_eq!(reg.tracked_resources(), 0);
    surviving_handle.track_owner(&owner(&reg, 26)).unwrap();

    assert_eq!(reg.tracked_resources(), 0);
    assert_eq!(reg.tracked_owners(), 0);
}

#[test]
fn owner_down_hook_panic_is_contained() {
    struct PanicHook;
    impl NifResource for PanicHook {
        const RESOURCE_NAME: &'static str = "panic_hook";
        fn live_count() -> &'static AtomicUsize {
            static COUNT: AtomicUsize = AtomicUsize::new(0);
            &COUNT
        }
    }
    impl OnOwnerDown for PanicHook {
        fn on_owner_down(&self, _owner: &dreamvm_term::Pid) {
            panic!("hook boom");
        }
    }

    let reg = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));

    let res = Resource::new(PanicHook);
    res.track_owner(&owner(&reg, 3)).unwrap();
    // A panicking hook must not unwind into the exit sweep. fire returns
    // normally; this test reaching its end proves containment.
    assert_eq!(reg.fire_owner_down(&pid(3)), 1);
}

// ---------------------------------------------------------------------------
// resource_info counting
// ---------------------------------------------------------------------------

#[test]
fn resource_info_counts_live_instances() {
    let base = resource_info_one("count_probe").expect("count_probe registered");

    let a = Resource::new(CountProbe);
    let b = Resource::new(CountProbe);
    assert_eq!(
        resource_info_one("count_probe"),
        Some(base + 2),
        "two live instances bump the count"
    );

    drop(a);
    assert_eq!(resource_info_one("count_probe"), Some(base + 1));
    drop(b);
    assert_eq!(resource_info_one("count_probe"), Some(base));
}

#[test]
fn resource_info_unknown_type_is_none() {
    assert_eq!(resource_info_one("no_such_resource_type"), None);
}

// ---------------------------------------------------------------------------
// Typed downcast (FromResourceRef); the Term leg lives in dreamvm-test
// ---------------------------------------------------------------------------

#[test]
fn typed_downcast_round_trips_the_concrete_type() {
    let owner_downs = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let res = Resource::new(Widget {
        owner_downs,
        drops: Arc::clone(&drops),
    });

    let rref = res.as_resource_ref();
    let recovered = Resource::<Widget>::from_resource_ref(&rref).expect("downcast succeeds");
    // Shares the allocation, not a copy.
    assert!(recovered.strong_count() >= 2);
}

/// A throwaway type for the wrong-type downcast: it must merely differ from
/// `Widget`. Deliberately NOT `CountProbe` -- that type's live counter feeds
/// the counting test's absolute assertions (see its doc comment).
struct MismatchProbe;

impl NifResource for MismatchProbe {
    const RESOURCE_NAME: &'static str = "mismatch_probe";
    fn live_count() -> &'static AtomicUsize {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        &COUNT
    }
}

#[test]
fn typed_downcast_wrong_type_is_type_mismatch() {
    let res = Resource::new(MismatchProbe);
    let rref = res.as_resource_ref();
    let err = Resource::<Widget>::from_resource_ref(&rref).unwrap_err();
    assert!(
        matches!(err, ResourceError::TypeMismatch { .. }),
        "downcasting to the wrong type is a TypeMismatch, got {err:?}"
    );
}

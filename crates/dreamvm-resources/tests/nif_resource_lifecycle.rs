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
    NifResource, OnOwnerDown, Resource, ResourceError, ResourceOwnerRegistry, resource_info_one,
    resource_registry,
};
use dreamvm_term::Pid;

fn pid(n: u32) -> Pid {
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
    Pid::new(erly_symbols::Pid::new(node, n, 0, 0))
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
    fn on_owner_down(&self, _owner: &Pid) {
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
    let res = Resource::new(0u64);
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
    let res = Resource::new(DropProbe(Arc::clone(&drops)));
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
    let res = Resource::new(PanicOnDrop);
    // force_close drops the value; the panic must be contained. If it
    // escaped, this test would unwind and fail.
    res.close();
}

#[test]
fn panicking_drop_is_caught_on_natural_drop() {
    let res = Resource::new(PanicOnDrop);
    // Last handle drops -> ResourceInner::drop -> caught T::drop.
    drop(res);
}

// ---------------------------------------------------------------------------
// Owner-down: fires once, before GC force-close, and follows resource lifetime
// ---------------------------------------------------------------------------

#[test]
fn owner_down_fires_once_before_close_and_is_idempotent() {
    let reg = Arc::new(ResourceOwnerRegistry::new());
    resource_registry::set_current_registry(Arc::clone(&reg));

    let owner_downs = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let res = Resource::new_nif(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::clone(&drops),
    });
    res.track_owner(pid(1));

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

    resource_registry::clear_current_registry();
}

#[test]
fn tracking_the_same_owner_twice_registers_one_hook() {
    let reg = Arc::new(ResourceOwnerRegistry::new());
    resource_registry::set_current_registry(Arc::clone(&reg));

    let owner_downs = Arc::new(AtomicUsize::new(0));
    let res = Resource::new_nif(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::new(AtomicUsize::new(0)),
    });
    let owner = pid(10);
    res.track_owner(owner.clone());
    res.track_owner(owner.clone());

    assert_eq!(reg.tracked_owners(), 1);
    assert_eq!(reg.fire_owner_down(&owner), 1);
    assert_eq!(owner_downs.load(Ordering::SeqCst), 1);

    resource_registry::clear_current_registry();
}

#[test]
fn tracking_a_new_owner_replaces_the_old_registration() {
    let reg = Arc::new(ResourceOwnerRegistry::new());
    resource_registry::set_current_registry(Arc::clone(&reg));

    let owner_downs = Arc::new(AtomicUsize::new(0));
    let res = Resource::new_nif(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::new(AtomicUsize::new(0)),
    });
    let old_owner = pid(20);
    let new_owner = pid(21);
    res.track_owner(old_owner.clone());
    res.track_owner(new_owner.clone());

    assert_eq!(reg.tracked_owners(), 1);
    assert_eq!(reg.fire_owner_down(&old_owner), 0);
    assert_eq!(owner_downs.load(Ordering::SeqCst), 0);
    assert_eq!(reg.fire_owner_down(&new_owner), 1);
    assert_eq!(owner_downs.load(Ordering::SeqCst), 1);

    resource_registry::clear_current_registry();
}

#[test]
fn concurrent_owner_updates_leave_one_registration() {
    let reg = Arc::new(ResourceOwnerRegistry::new());
    let owner_downs = Arc::new(AtomicUsize::new(0));
    let res = Resource::new_nif(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::new(AtomicUsize::new(0)),
    });
    let barrier = Arc::new(std::sync::Barrier::new(3));

    let track = |owner: Pid| {
        let reg = Arc::clone(&reg);
        let res = res.clone();
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            resource_registry::set_current_registry(reg);
            barrier.wait();
            res.track_owner(owner);
            resource_registry::clear_current_registry();
        })
    };
    let first = pid(30);
    let second = pid(31);
    let first_update = track(first.clone());
    let second_update = track(second.clone());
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
    let reg = Arc::new(ResourceOwnerRegistry::new());
    resource_registry::set_current_registry(Arc::clone(&reg));

    let owner_downs = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let res = Resource::new_nif(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::clone(&drops),
    });
    res.track_owner(pid(2));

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

    resource_registry::clear_current_registry();
}

#[test]
fn dropped_resources_do_not_accumulate_under_a_long_lived_owner() {
    let reg = Arc::new(ResourceOwnerRegistry::new());
    resource_registry::set_current_registry(Arc::clone(&reg));
    let owner = pid(22);

    for _ in 0..1_000 {
        let res = Resource::new_nif(Widget {
            owner_downs: Arc::new(AtomicUsize::new(0)),
            drops: Arc::new(AtomicUsize::new(0)),
        });
        res.track_owner(owner.clone());
        drop(res);
        assert_eq!(reg.tracked_resources(), 0);
    }
    assert_eq!(reg.tracked_owners(), 0);

    resource_registry::clear_current_registry();
}

#[test]
fn tracking_in_a_new_vm_registry_removes_the_old_vm_registration() {
    let old_reg = Arc::new(ResourceOwnerRegistry::new());
    let new_reg = Arc::new(ResourceOwnerRegistry::new());
    let owner_downs = Arc::new(AtomicUsize::new(0));
    let res = Resource::new_nif(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::new(AtomicUsize::new(0)),
    });
    let old_owner = pid(23);
    let new_owner = pid(24);

    resource_registry::set_current_registry(Arc::clone(&old_reg));
    res.track_owner(old_owner.clone());
    resource_registry::set_current_registry(Arc::clone(&new_reg));
    res.track_owner(new_owner.clone());

    assert_eq!(old_reg.tracked_resources(), 0);
    assert_eq!(old_reg.tracked_owners(), 0);
    assert_eq!(new_reg.tracked_resources(), 1);
    assert_eq!(old_reg.fire_owner_down(&old_owner), 0);
    assert_eq!(new_reg.fire_owner_down(&new_owner), 1);
    assert_eq!(owner_downs.load(Ordering::SeqCst), 1);

    resource_registry::clear_current_registry();
}

#[test]
fn a_closed_resource_cannot_acquire_an_owner_registration() {
    let reg = Arc::new(ResourceOwnerRegistry::new());
    resource_registry::set_current_registry(Arc::clone(&reg));
    let res = Resource::new_nif(Widget {
        owner_downs: Arc::new(AtomicUsize::new(0)),
        drops: Arc::new(AtomicUsize::new(0)),
    });
    res.track_owner(pid(25));
    assert_eq!(reg.tracked_resources(), 1);
    let surviving_handle = res.clone();

    res.close();
    assert_eq!(reg.tracked_resources(), 0);
    surviving_handle.track_owner(pid(26));

    assert_eq!(reg.tracked_resources(), 0);
    assert_eq!(reg.tracked_owners(), 0);

    resource_registry::clear_current_registry();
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
        fn on_owner_down(&self, _owner: &Pid) {
            panic!("hook boom");
        }
    }

    let reg = Arc::new(ResourceOwnerRegistry::new());
    resource_registry::set_current_registry(Arc::clone(&reg));

    let res = Resource::new_nif(PanicHook);
    res.track_owner(pid(3));
    // A panicking hook must not unwind into the exit sweep. fire returns
    // normally; this test reaching its end proves containment.
    assert_eq!(reg.fire_owner_down(&pid(3)), 1);

    resource_registry::clear_current_registry();
}

// ---------------------------------------------------------------------------
// resource_info counting
// ---------------------------------------------------------------------------

#[test]
fn resource_info_counts_live_instances() {
    let base = resource_info_one("count_probe").expect("count_probe registered");

    let a = Resource::new_nif(CountProbe);
    let b = Resource::new_nif(CountProbe);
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
    let res = Resource::new_nif(Widget {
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
    let res = Resource::new_nif(MismatchProbe);
    let rref = res.as_resource_ref();
    let err = Resource::<Widget>::from_resource_ref(&rref).unwrap_err();
    assert!(
        matches!(err, ResourceError::TypeMismatch { .. }),
        "downcasting to the wrong type is a TypeMismatch, got {err:?}"
    );
}

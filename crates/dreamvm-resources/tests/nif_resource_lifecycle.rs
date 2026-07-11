//! NIF-3 resource lifecycle: typed downcast, owner-down hook, poison (P3),
//! drop-catch (P7), and `dreamvm:resource_info` counting.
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
// P3: poisoned resource behaves as a dead resource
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

    // P3: access is refused with a defined error, not undefined behaviour, and
    // never hands back the possibly-torn value.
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

// ---------------------------------------------------------------------------
// P7: a panicking T::drop is caught, never unwinds into the collector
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
    // force_close drops the value; the panic must be contained (P7). If it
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
// Owner-down: fires once, before GC force-close, skips dead weaks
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
fn owner_down_skips_a_resource_already_collected() {
    let reg = Arc::new(ResourceOwnerRegistry::new());
    resource_registry::set_current_registry(Arc::clone(&reg));

    let owner_downs = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let res = Resource::new_nif(Widget {
        owner_downs: Arc::clone(&owner_downs),
        drops: Arc::clone(&drops),
    });
    res.track_owner(pid(2));

    // Resource is collected while its owner is still alive: the weak dies.
    drop(res);
    assert_eq!(drops.load(Ordering::SeqCst), 1, "collected normally");

    // Owner exits later: nothing to fire (weak is dead), no panic, no re-drop.
    assert_eq!(reg.fire_owner_down(&pid(2)), 0);
    assert_eq!(owner_downs.load(Ordering::SeqCst), 0);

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
    // A panicking hook must not unwind into the exit sweep (P7). fire returns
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

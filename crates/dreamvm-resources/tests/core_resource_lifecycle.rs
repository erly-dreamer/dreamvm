#![forbid(unsafe_code)]

//! Integration tests for `dreamvm_resources::core_resource` backed directly by
//! `dreamvm_core_heap::cold_resources` (`HDR_COLD_HANDLE`, `KeepGuard`,
//! `PendingFinalizerQueue`, `CaughtDispatch`, and `CoreResourceOwnerRegistry`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use dreamvm_core_heap::cold_resources::{
    ColdResourceTable, ResourceMonitor, SharedColdResourceTable,
};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::RawWord;
use dreamvm_resources::Resource;
use dreamvm_resources::core_resource::{
    CoreOnOwnerDown, CorePid, CoreResource, CoreResourceOwner, CoreResourceOwnerRegistry,
    CoreResourceTypeRegistry, NifResource, ResourceError, ResourceOwnerError, ResourceTypeInfo,
    add_monitor_in_cold_table, core_resource_lookup_probe, drain_cold_finalizers_caught,
    drain_shared_cold_finalizers_caught, in_caught_dispatch, resource_info_one,
    with_core_resource_owner,
};

struct CountedCursor {
    offset: usize,
    dropped_in_caught: Arc<AtomicBool>,
    panic_on_drop: bool,
}

static CURSOR_LIVE_COUNT: AtomicUsize = AtomicUsize::new(0);

impl NifResource for CountedCursor {
    const RESOURCE_NAME: &'static str = "core_test_counted_cursor";

    fn live_count() -> &'static AtomicUsize {
        &CURSOR_LIVE_COUNT
    }
}

inventory::submit! {
    ResourceTypeInfo {
        name: CountedCursor::RESOURCE_NAME,
        live: || dreamvm_resources::core_resource::load_count(CountedCursor::live_count()),
    }
}

impl Drop for CountedCursor {
    fn drop(&mut self) {
        if in_caught_dispatch() {
            self.dropped_in_caught.store(true, Ordering::SeqCst);
        }
        assert!(
            !self.panic_on_drop,
            "deliberate CountedCursor destructor panic"
        );
    }
}

struct OwnedSocket {
    owner_down_pid: Arc<AtomicUsize>,
    panic_on_down: bool,
}

static OWNED_SOCKET_COUNT: AtomicUsize = AtomicUsize::new(0);

impl NifResource for OwnedSocket {
    const RESOURCE_NAME: &'static str = "core_test_owned_socket";

    fn live_count() -> &'static AtomicUsize {
        &OWNED_SOCKET_COUNT
    }
}

impl CoreOnOwnerDown for OwnedSocket {
    fn on_owner_down(&self, owner: erly_symbols::Pid) {
        assert!(
            in_caught_dispatch(),
            "on_owner_down must run inside CaughtDispatch"
        );
        self.owner_down_pid
            .store(owner.id() as usize, Ordering::SeqCst);
        assert!(
            !self.panic_on_down,
            "deliberate OwnedSocket::on_owner_down panic"
        );
    }
}

#[test]
fn cold_handle_boxing_turn_read_and_keep_guard_defer_finalizer_and_monitors() {
    let mut region = RegionOwner::with_capacity(256, 64);
    let mut table = ColdResourceTable::new();
    let dropped_in_caught = Arc::new(AtomicBool::new(false));

    let baseline = resource_info_one(CountedCursor::RESOURCE_NAME).unwrap_or(0);

    let res = CoreResource::new(CountedCursor {
        offset: 42,
        dropped_in_caught: Arc::clone(&dropped_in_caught),
        panic_on_drop: false,
    });
    assert_eq!(
        resource_info_one(CountedCursor::RESOURCE_NAME),
        Some(baseline + 1)
    );

    // Allocate 2-word HDR_COLD_HANDLE in young heap and verify TurnRead round-trip.
    let ((id, raw_word), _overflow) = region
        .with_heap_mut(|hm| res.alloc_boxed_in_heap(hm, &mut table))
        .expect("valid region");
    assert_eq!(core_resource_lookup_probe(&table, 999, 1), None);

    region
        .with_turn_read(raw_word, |read, brand| {
            let recovered = CoreResource::<CountedCursor>::from_turn_read(read, &table, brand)
                .expect("live slot");
            assert_eq!(recovered.with_value(|c| c.offset), Ok(42));
            assert_eq!(
                CoreResource::<u64>::from_turn_read(read, &table, brand).unwrap_err(),
                ResourceError::TypeMismatch {
                    expected: std::any::type_name::<u64>(),
                    actual: CountedCursor::RESOURCE_NAME,
                }
            );
        })
        .expect("valid turn read");

    // Attach a monitor and acquire an external KeepGuard (`ColdResourceArc`).
    let mon = ResourceMonitor {
        pid_raw: RawWord::pid(77, 1),
        ref_raw: RawWord::small(9001),
    };
    assert!(add_monitor_in_cold_table(&mut table, id, mon));
    let keep = CoreResource::<CountedCursor>::get_keep_from_cold_table(&table, id)
        .expect("keep guard acquired");
    drop(res);

    // Retire the heap handle while `keep` is still alive: destructor and monitor MUST defer!
    assert!(table.retire_handle(id));
    let stats_early = drain_cold_finalizers_caught(&mut table);
    assert_eq!(stats_early.drained_resources, 0);
    assert!(stats_early.demonitored.is_empty());
    assert_eq!(keep.with_value(|c| c.offset), Ok(42));

    // Dropping the last KeepGuard enqueues the deferred finalizer + monitor!
    drop(keep);
    let stats_final = drain_cold_finalizers_caught(&mut table);
    assert_eq!(stats_final.drained_resources, 1);
    assert_eq!(stats_final.demonitored, vec![mon]);
    assert!(dropped_in_caught.load(Ordering::SeqCst));
    assert_eq!(
        resource_info_one(CountedCursor::RESOURCE_NAME),
        Some(baseline)
    );
}

#[test]
fn panicking_destructor_is_contained_without_aborting_drain() {
    let shared_table = SharedColdResourceTable::new();
    let ok_dropped = Arc::new(AtomicBool::new(false));
    let panic_dropped = Arc::new(AtomicBool::new(false));

    let r_panic = CoreResource::new(CountedCursor {
        offset: 1,
        dropped_in_caught: Arc::clone(&panic_dropped),
        panic_on_drop: true,
    });
    let r_ok = CoreResource::new(CountedCursor {
        offset: 2,
        dropped_in_caught: Arc::clone(&ok_dropped),
        panic_on_drop: false,
    });

    let cold1 = r_panic.shared_cold_ref(&shared_table);
    let cold2 = r_ok.shared_cold_ref(&shared_table);
    drop(r_panic);
    drop(r_ok);

    assert!(shared_table.retire_handle(cold1.id()));
    // Dropping the last custody retires the other slot without an explicit close.
    drop(cold2);
    drop(cold1);
    assert_eq!(shared_table.live_count(), 0);

    let stats = drain_shared_cold_finalizers_caught(&shared_table);
    assert_eq!(stats.drained_resources, 2);
    assert_eq!(stats.panicked_destructors, 0); // `CoreResourceInner::drop` catches inner `T::drop` panic!
    assert!(panic_dropped.load(Ordering::SeqCst));
    assert!(ok_dropped.load(Ordering::SeqCst));

    // Verify `core_resource_lookup_probe` on an unregistered `u64` resource.
    let mut plain_table = ColdResourceTable::new();
    let u64_res = CoreResource::new_unregistered(123_456_u64);
    let u64_id = u64_res.alloc_in_cold_table(&mut plain_table);
    assert_eq!(
        core_resource_lookup_probe(&plain_table, u64_id.slot_idx, u64_id.generation),
        Some(123_456)
    );
}

#[test]
fn owner_down_registry_isolates_panics_and_revokes_exited_or_stopped_owners() {
    let registry = Arc::new(CoreResourceOwnerRegistry::new());
    let owner_pid = CorePid::new(404, 2);
    let owner = registry.owner_for(owner_pid);

    let captured = with_core_resource_owner(owner.clone(), || {
        CoreResourceOwner::current().expect("ambient owner installed")
    });
    assert_eq!(captured.pid(), owner_pid);
    assert!(CoreResourceOwner::current().is_none());

    let seen_panic = Arc::new(AtomicUsize::new(0));
    let seen_clean = Arc::new(AtomicUsize::new(0));
    let _sock_panic = CoreResource::new_owned(
        OwnedSocket {
            owner_down_pid: Arc::clone(&seen_panic),
            panic_on_down: true,
        },
        &owner,
    )
    .expect("live owner");
    let _sock_clean = CoreResource::new_owned(
        OwnedSocket {
            owner_down_pid: Arc::clone(&seen_clean),
            panic_on_down: false,
        },
        &owner,
    )
    .expect("live owner");

    assert_eq!(registry.fire_owner_down(owner_pid), 2);
    assert_eq!(seen_panic.load(Ordering::SeqCst), 404);
    assert_eq!(seen_clean.load(Ordering::SeqCst), 404);

    // Late registration after process exit is rejected with `OwnerExited`.
    let late = CoreResource::new_owned(
        OwnedSocket {
            owner_down_pid: Arc::new(AtomicUsize::new(0)),
            panic_on_down: false,
        },
        &owner,
    );
    assert_eq!(late.unwrap_err(), ResourceOwnerError::OwnerExited);

    // An owner capability minted before shutdown is rejected at registration
    // with `VmStopped` once the VM has stopped.
    let other_owner = registry.owner_for(CorePid::new(505, 1));
    registry.stop_vm();
    let stopped = CoreResource::new_owned(
        OwnedSocket {
            owner_down_pid: Arc::new(AtomicUsize::new(0)),
            panic_on_down: false,
        },
        &other_owner,
    );
    assert_eq!(stopped.unwrap_err(), ResourceOwnerError::VmStopped);
}

#[test]
fn resource_alias_boxes_onto_cold_resource_table_and_type_registry_assigns_ids() {
    let type_reg = CoreResourceTypeRegistry::new();
    let id_a = type_reg.register_type::<CountedCursor>("Elixir.Test", "Cursor");
    let id_a_again = type_reg.register_type::<CountedCursor>("Elixir.Test", "Cursor");
    let id_b = type_reg.register_type::<OwnedSocket>("Elixir.Test", "Socket");
    assert_eq!(id_a, id_a_again);
    assert_ne!(id_a, id_b);
    assert_eq!(type_reg.lookup_type_id::<CountedCursor>(), Some(id_a));

    let mut region = RegionOwner::with_capacity(128, 32);
    let mut table = ColdResourceTable::new();
    // `Resource` is the crate's current short alias for `CoreResource`; this
    // exercises that alias through the cold-table boxing path directly.
    let resource = Resource::new(CountedCursor {
        offset: 777,
        dropped_in_caught: Arc::new(AtomicBool::new(false)),
        panic_on_drop: false,
    });
    let ((_id, raw), _overflow) = region
        .with_heap_mut(|hm| resource.alloc_boxed_in_heap(hm, &mut table))
        .expect("valid region");
    region
        .with_turn_read(raw, |read, brand| {
            let decoded = Resource::<CountedCursor>::from_turn_read(read, &table, brand)
                .expect("Resource alias recovered from ColdResourceTable");
            assert_eq!(decoded.with_value(|c| c.offset), Ok(777));
        })
        .expect("valid turn read");
}

/// A label that re-enters the registry while it converts. `register_type`
/// must convert labels before it takes the write guard: the standard
/// `RwLock` is not reentrant, so converting under the guard deadlocks the
/// same-thread read in `lookup_type_id`.
struct SelfLookingUpLabel<'a> {
    registry: &'a CoreResourceTypeRegistry,
}

impl From<SelfLookingUpLabel<'_>> for String {
    fn from(label: SelfLookingUpLabel<'_>) -> String {
        let _ = label.registry.lookup_type_id::<CountedCursor>();
        "Reentrant.Test".to_string()
    }
}

#[test]
fn register_type_converts_labels_outside_the_registry_write_guard() {
    let type_reg = CoreResourceTypeRegistry::new();

    let id = type_reg.register_type::<CountedCursor>(
        SelfLookingUpLabel {
            registry: &type_reg,
        },
        "Cursor",
    );
    assert_eq!(type_reg.lookup_type_id::<CountedCursor>(), Some(id));

    let id_again = type_reg.register_type::<CountedCursor>(
        SelfLookingUpLabel {
            registry: &type_reg,
        },
        "Cursor",
    );
    assert_eq!(id, id_again);
}

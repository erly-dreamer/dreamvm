use super::*;
use dreamvm_nif::{Decode, DecodeCursor, DecodeProgress, OwnedDecodeRejection};
use dreamvm_resources::Resource;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[derive(Default)]
struct Drops {
    source: AtomicUsize,
    decoded: AtomicUsize,
    spec: AtomicUsize,
}
struct Tracked(Arc<Drops>);
impl Drop for Tracked {
    fn drop(&mut self) {
        self.0.source.fetch_add(1, Ordering::SeqCst);
        panic!("source_drop");
    }
}
struct Decoded {
    resource: Resource<Tracked>,
}
impl Drop for Decoded {
    fn drop(&mut self) {
        self.resource
            .with_value(|value| {
                value.0.decoded.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        panic!("decoded_drop");
    }
}
impl Decode for Decoded {
    type State = <Resource<Tracked> as Decode>::State;
    const RETAINS_CURRENT_NODE: bool = true;

    fn begin_decode() -> Self::State {
        Resource::<Tracked>::begin_decode()
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        match Resource::<Tracked>::resume_decode(state, cursor, work_budget) {
            DecodeProgress::Ready {
                value,
                work_charged,
            } => DecodeProgress::Ready {
                value: Self { resource: value },
                work_charged,
            },
            DecodeProgress::Pending { work_charged } => {
                DecodeProgress::Pending { work_charged }
            }
            DecodeProgress::NeedCursorCapacity {
                work_charged,
                required,
            } => DecodeProgress::NeedCursorCapacity {
                work_charged,
                required,
            },
            DecodeProgress::NeedCapacity {
                work_charged,
                additional,
            } => DecodeProgress::NeedCapacity {
                work_charged,
                additional,
            },
            DecodeProgress::Failed {
                error,
                work_charged,
            } => DecodeProgress::Failed {
                error,
                work_charged,
            },
            DecodeProgress::Rejected {
                rejection,
                work_charged,
            } => DecodeProgress::Rejected {
                rejection,
                work_charged,
            },
        }
    }
}
struct StorageRefusal;
impl Decode for StorageRefusal {
    type State = ();

    fn begin_decode() -> Self::State {}

    fn resume_decode(
        _state: &mut Self::State,
        _cursor: &mut DecodeCursor,
        _work_budget: usize,
    ) -> DecodeProgress<Self> {
        DecodeProgress::Rejected {
            rejection: OwnedDecodeRejection::Storage,
            work_charged: 0,
        }
    }
}
struct Capture(Arc<Drops>);
impl Drop for Capture {
    fn drop(&mut self) {
        self.0.spec.fetch_add(1, Ordering::SeqCst);
        panic!("spec_drop");
    }
}
struct Idle;
impl crate::TypedGenServer for Idle {
    type Calls = crate::NoMessage;
    type Cast = crate::NoMessage;
    type Info = crate::NoMessage;
}
fn specification(init: &Decoded) -> crate::ServiceSpec {
    let capture = Capture(
        init.resource
            .with_value(|value| Arc::clone(&value.0))
            .unwrap(),
    );
    crate::ServiceSpec::typed(move || {
        std::hint::black_box(&capture);
        Idle
    })
}

fn original_source(drops: &Arc<Drops>) -> OwnedTerm {
    let vm = crate::Vm::start_blocking(crate::VmConfig::new()).unwrap();
    let source = vm
        .node()
        .eval_selected_sources_blocking(
            "erlang",
            "hd",
            vec![dreamvm_nif::EncodeSource::from_owned(vec![
                Resource::new_unregistered(Tracked(Arc::clone(drops))),
            ])],
            Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(vm.stop_blocking(), crate::ShutdownOutcome::Drained);
    assert_eq!(drops.source.load(Ordering::SeqCst), 0);
    source
}

#[test]
fn registration_refusal_returns_the_original_resource_graph() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    for storage in [false, true] {
        let drops = Arc::new(Drops::default());
        let source = original_source(&drops);
        let identity = source.as_resource_ref().unwrap().unwrap();
        let result = if storage {
            prepare_registered_service::<StorageRefusal>(
                source,
                Atom::known("unused"),
                runtime.handle(),
                |_| unreachable!("storage refusal cannot call the constructor"),
            )
        } else {
            prepare_registered_service::<i64>(
                source,
                Atom::known("unused"),
                runtime.handle(),
                |_| unreachable!("type refusal cannot call the constructor"),
            )
        };
        let Err(refusal) = result else {
            panic!("a refused decode cannot plan a child");
        };
        assert!(if storage {
            matches!(refusal.kind, SelectedNativeChildFactoryRefusalKind::Storage)
        } else {
            matches!(refusal.kind, SelectedNativeChildFactoryRefusalKind::Badarg)
        });
        assert!(
            refusal
                .arguments
                .as_resource_ref()
                .unwrap()
                .unwrap()
                .ptr_eq(&identity)
        );
        drop(identity);
        assert_eq!(drops.source.load(Ordering::SeqCst), 0);
        drop(refusal);
        assert_eq!(drops.source.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn registration_retirement_preserves_the_first_incident_and_all_owners() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    for constructor_panics in [false, true] {
        let drops = Arc::new(Drops::default());
        let source = original_source(&drops);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            prepare_registered_service::<Decoded>(
                source,
                Atom::known("unused"),
                runtime.handle(),
                |init| {
                    if constructor_panics {
                        panic!("constructor_panic");
                    }
                    specification(init)
                },
            )
        }));
        let Err(incident) = outcome else {
            panic!("a first incident cannot publish a child plan");
        };
        assert_eq!(
            incident.downcast_ref::<&str>(),
            Some(&if constructor_panics {
                "constructor_panic"
            } else {
                "decoded_drop"
            })
        );
        crate::process_tier::retire_native_home_value(incident);
        assert_eq!(drops.source.load(Ordering::SeqCst), 1);
        assert_eq!(drops.decoded.load(Ordering::SeqCst), 1);
        assert_eq!(
            drops.spec.load(Ordering::SeqCst),
            usize::from(!constructor_panics)
        );
    }
}

fn never_prepared(
    _: OwnedTerm,
    _: Atom,
    _: &Handle,
) -> Result<PlannedChild, SelectedNativeChildFactoryRefusal> {
    unreachable!("registration indexing never prepares a service")
}

static WORKER_A: CompiledNativeChildRegistration = CompiledNativeChildRegistration {
    name: "worker",
    prepare: never_prepared,
};
static WORKER_B: CompiledNativeChildRegistration = CompiledNativeChildRegistration {
    name: "worker",
    prepare: never_prepared,
};
static OTHER: CompiledNativeChildRegistration = CompiledNativeChildRegistration {
    name: "other",
    prepare: never_prepared,
};
static SHADOW_NET_KERNEL: CompiledNativeChildRegistration = CompiledNativeChildRegistration {
    name: NET_KERNEL_TYPE,
    prepare: never_prepared,
};

#[test]
fn distinct_registrations_are_indexed_by_type_name() {
    let index = index_registrations([&WORKER_A, &OTHER]).unwrap();
    assert!(std::ptr::eq(index["worker"], &WORKER_A));
    assert!(std::ptr::eq(index["other"], &OTHER));
}

#[test]
fn a_type_registered_twice_is_a_conflict_whatever_the_link_order() {
    for order in [
        [&WORKER_A, &OTHER, &WORKER_B],
        [&WORKER_B, &OTHER, &WORKER_A],
    ] {
        assert_eq!(
            index_registrations(order).err().expect("duplicate type"),
            RegistrationConflict("worker")
        );
    }
}

#[test]
fn a_registration_cannot_shadow_the_runtime_net_kernel() {
    assert_eq!(
        index_registrations([&SHADOW_NET_KERNEL])
            .err()
            .expect("reserved type"),
        RegistrationConflict(NET_KERNEL_TYPE)
    );
}

fn auth_launch_scheduler() -> dreamvm_sched::Scheduler {
    dreamvm_sched::Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    )
    .expect("qualified auth launch VM")
}

fn set_auth_launch_peer(
    scheduler: &dreamvm_sched::Scheduler,
    key: dreamvm_term::PersistentRoot,
    value: dreamvm_term::PersistentRoot,
) {
    let registries = scheduler.vm_registries();
    let mut store = registries.cookies.write().unwrap();
    let mutation = store
        .per_node
        .prepare_independent_put(key, value)
        .unwrap_or_else(|_| panic!("auth launch peer inputs are independent"));
    let (next, unused, unused_key) = mutation.into_point_parts();
    let previous = std::mem::replace(&mut store.per_node, next);
    drop(store);
    drop((previous, unused, unused_key));
}

#[test]
fn auth_launch_capture_keeps_explicit_empty_and_original_peer_atoms() {
    use dreamvm_bif_erlang::vm_registries::AuthLaunchInitialization;
    use dreamvm_term::{PersistentRoot, PortableImmediate};
    let scheduler = auth_launch_scheduler();
    let registries = scheduler.vm_registries();
    registries.cookies.write().unwrap().default_cookie =
        Some(OwnedTerm::portable_atom(Atom::known("")));
    set_auth_launch_peer(
        &scheduler,
        PersistentRoot::inline(PortableImmediate::atom(Atom::known("peer@host"))),
        PersistentRoot::inline(PortableImmediate::atom(Atom::known("original"))),
    );
    capture_auth_launch_initialization(&scheduler);
    let previous = registries
        .cookies
        .write()
        .unwrap()
        .default_cookie
        .replace(OwnedTerm::portable_atom(Atom::known("later")));
    drop(previous);
    set_auth_launch_peer(
        &scheduler,
        PersistentRoot::inline(PortableImmediate::atom(Atom::known("peer@host"))),
        PersistentRoot::inline(PortableImmediate::atom(Atom::known("later"))),
    );
    let store = registries.cookies.read().unwrap();
    let AuthLaunchInitialization::Configured { cookie, peers } =
        store.auth_launch.get().unwrap().as_ref().unwrap()
    else {
        panic!("an explicit empty cookie remains configured");
    };
    assert_eq!(cookie.as_str(), "");
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].0.as_str(), "peer@host");
    assert_eq!(peers[0].1.as_str(), "original");
}

#[test]
fn auth_launch_capture_preserves_absence_and_invalid_cookie_errors() {
    use dreamvm_bif_erlang::vm_registries::{AuthLaunchInitialization, CookieProjectionError};
    use dreamvm_term::{PersistentRoot, PortableImmediate};
    for invalid in 0..4 {
        let scheduler = auth_launch_scheduler();
        let registries = scheduler.vm_registries();
        if invalid != 0 {
            registries.cookies.write().unwrap().default_cookie = Some(if invalid == 3 {
                OwnedTerm::portable_small(7).unwrap()
            } else {
                OwnedTerm::portable_atom(Atom::known("seed"))
            });
        }
        let atom = || PersistentRoot::inline(PortableImmediate::atom(Atom::known("peer")));
        let small = || PersistentRoot::inline(PortableImmediate::small(7).unwrap());
        set_auth_launch_peer(
            &scheduler,
            if invalid == 1 { small() } else { atom() },
            if invalid == 2 || invalid == 0 {
                small()
            } else {
                atom()
            },
        );
        capture_auth_launch_initialization(&scheduler);
        let store = registries.cookies.read().unwrap();
        let launch = store.auth_launch.get().unwrap();
        if invalid == 0 {
            assert!(matches!(launch, Ok(AuthLaunchInitialization::Otp)));
        } else {
            assert!(matches!(launch, Err(CookieProjectionError::InvalidCookie)));
        }
    }
}

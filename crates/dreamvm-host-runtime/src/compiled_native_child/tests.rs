use super::*;
use dreamvm_nif::{
    ConvError, Decode, OwnedDecodeRejection, SelectedDecodeProgress, SelectedNodeId,
    SelectedTermDocument,
};
use dreamvm_resources::Resource;
use std::{
    convert::Infallible,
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
    type State = Infallible;
    fn decode_owned_root(source: &OwnedTerm) -> Option<Result<Self, OwnedDecodeRejection>> {
        Resource::<Tracked>::decode_owned_root(source)
            .map(|result| result.map(|resource| Self { resource }))
    }
    fn begin_decode(_: &SelectedTermDocument, _: SelectedNodeId) -> Result<Infallible, ConvError> {
        Err(ConvError::wrong_type("resource", "other"))
    }
    fn resume_decode(
        state: &mut Infallible,
        _: &SelectedTermDocument,
        _: usize,
    ) -> SelectedDecodeProgress<Self> {
        match *state {}
    }
}
struct StorageRefusal;
impl Decode for StorageRefusal {
    type State = Infallible;
    fn decode_owned_root(_: &OwnedTerm) -> Option<Result<Self, OwnedDecodeRejection>> {
        Some(Err(OwnedDecodeRejection::Storage))
    }
    fn begin_decode(_: &SelectedTermDocument, _: SelectedNodeId) -> Result<Infallible, ConvError> {
        Err(ConvError::wrong_type("resource", "other"))
    }
    fn resume_decode(
        state: &mut Infallible,
        _: &SelectedTermDocument,
        _: usize,
    ) -> SelectedDecodeProgress<Self> {
        match *state {}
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
            vec![dreamvm_nif::SelectedEncodeSource::from_owned(vec![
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

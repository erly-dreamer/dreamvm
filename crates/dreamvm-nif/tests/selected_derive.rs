//! External-crate coverage for the selected derive boundary.

#![cfg(feature = "derive")]

#[test]
fn selected_derives_choose_the_dependency_owned_backend() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui-selected/selected_nested.rs");
    cases.pass("tests/ui-selected/selected_named_variant.rs");
    cases.pass("tests/ui-selected/term_inferred_wire_name_legal.rs");
    cases.compile_fail("tests/ui-selected/term_untagged_removed.rs");
    cases.compile_fail("tests/ui-selected/term_wire_name_too_long.rs");
    cases.compile_fail("tests/ui-selected/term_inferred_wire_name_too_long.rs");
}

#[derive(Debug, PartialEq, dreamvm_nif::Encode, dreamvm_nif::Decode)]
enum NamedProtocol<T> {
    #[term(rename = "data")]
    Data {
        #[term(rename = "payload")]
        value: T,
        optional: Option<u64>,
        #[term(default)]
        count: u64,
    },
    Other {
        enabled: bool,
    },
}

#[derive(dreamvm_nif::Encode)]
struct NamedWirePayload {
    payload: u64,
    ignored: bool,
}

#[derive(dreamvm_nif::Encode)]
struct NestedUnknownFields {
    a_ignored: Vec<Vec<u64>>,
    z_answer: u64,
}

#[derive(Debug, PartialEq, dreamvm_nif::Decode)]
struct KnownAnswer {
    z_answer: u64,
}

struct TestOwner {
    _runtime: dreamvm_term::VmIdentityRuntimeOwner,
    _owner: dreamvm_term::TermDomainOwner,
    _lease: dreamvm_term::SchedulerTermLease,
}

fn decode_known_answer(payload: NestedUnknownFields) -> (KnownAnswer, usize) {
    use core::convert::Infallible;
    use dreamvm_nif::{EncodeRecipe, OwnedDecodeCapacityRequest, OwnedDecodeProgress};
    use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry};

    let recipe = EncodeRecipe::try_from_owned(payload)
        .unwrap_or_else(|_| panic!("nested unknown-field source recipe"));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (owner, lease) = runtime.claim_term_domain_owner().expect("one test owner");
    let (source, incident) =
        dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(&lease, plan, |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .expect("nested unknown-field map builds");
    assert!(!incident);
    let _fixture = TestOwner {
        _runtime: runtime,
        _owner: owner,
        _lease: lease,
    };

    let mut session = dreamvm_nif::OwnedDecodeSession::<KnownAnswer>::new(source);
    let mut work_charged = 0;
    loop {
        match session.resume(1) {
            OwnedDecodeProgress::Pending {
                session: next,
                work_charged: work,
            } => {
                assert!(work <= 1);
                work_charged += work;
                session = next;
            }
            OwnedDecodeProgress::NeedCapacity {
                session: next,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                work_charged: work,
            } => {
                work_charged += work;
                session = next
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|_| panic!("nested unknown-field cursor capacity"));
            }
            OwnedDecodeProgress::Ready {
                value,
                work_charged: work,
                ..
            } => {
                assert!(work <= 1);
                return (value, work_charged + work);
            }
            OwnedDecodeProgress::NeedCapacity { .. } => {
                panic!("scalar known field needs no output storage")
            }
            OwnedDecodeProgress::Failed { rejection, .. } => {
                panic!("unknown nested field decode rejected: {rejection:?}")
            }
        }
    }
}

#[test]
fn selected_derive_skips_nested_unknown_map_values_before_the_next_field() {
    let (small, small_work) = decode_known_answer(NestedUnknownFields {
        a_ignored: vec![vec![1, 2]],
        z_answer: 73,
    });
    let (large, large_work) = decode_known_answer(NestedUnknownFields {
        a_ignored: (0..2_048)
            .map(|value| vec![value, value + 1, value + 2])
            .collect(),
        z_answer: 73,
    });

    assert_eq!(small, KnownAnswer { z_answer: 73 });
    assert_eq!(large, small);
    assert_eq!(large_work, small_work);
}

#[test]
fn selected_named_enum_maps_retain_bounded_field_semantics() {
    use core::convert::Infallible;
    use dreamvm_nif::{OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession};
    use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry};

    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().expect("one test owner");
    let recipe = dreamvm_nif::EncodeRecipe::try_from_owned((
        dreamvm_nif::__private::Atom::known("data"),
        NamedWirePayload {
            payload: 42,
            ignored: true,
        },
    ))
    .unwrap_or_else(|_| panic!("named-map source encodes"));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (source, incident) =
        dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(&lease, plan, |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .expect("canonical named-map tuple builds");
    assert!(!incident);
    let mut session = OwnedDecodeSession::<NamedProtocol<u64>>::new(source);
    loop {
        match session.resume(1) {
            OwnedDecodeProgress::Pending {
                session: next,
                work_charged,
            } => {
                assert!(work_charged <= 1);
                session = next;
            }
            OwnedDecodeProgress::NeedCapacity {
                session: next,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = next
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|_| panic!("named-map cursor capacity"))
            }
            OwnedDecodeProgress::Ready { value, .. } => {
                assert_eq!(
                    value,
                    NamedProtocol::Data {
                        value: 42,
                        optional: None,
                        count: 0
                    }
                );
                break;
            }
            OwnedDecodeProgress::NeedCapacity { .. } => panic!("named-map scalar output capacity"),
            OwnedDecodeProgress::Failed { rejection, .. } => {
                panic!("named-map decode: {rejection:?}")
            }
        }
    }
}

#[derive(Debug, PartialEq, dreamvm_nif::Encode, dreamvm_nif::Decode)]
enum Command {
    Configure {
        retries: u64,
        note: Option<dreamvm_nif::__private::Atom>,
    },
}

#[test]
fn named_variant_omits_a_none_field_and_round_trips() {
    use core::convert::Infallible;
    use dreamvm_nif::{OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession};
    use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry};

    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().expect("one test owner");
    let original = Command::Configure {
        retries: 3,
        note: None,
    };
    let recipe = dreamvm_nif::EncodeRecipe::try_from_owned(original)
        .unwrap_or_else(|_| panic!("named variant encodes"));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (source, incident) =
        dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(&lease, plan, |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .expect("canonical named-variant tuple builds");
    assert!(!incident);
    let mut session = OwnedDecodeSession::<Command>::new(source);
    loop {
        match session.resume(1) {
            OwnedDecodeProgress::Pending { session: next, .. } => session = next,
            OwnedDecodeProgress::NeedCapacity {
                session: next,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = next
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|_| panic!("cursor capacity"))
            }
            OwnedDecodeProgress::Ready { value, .. } => {
                assert_eq!(
                    value,
                    Command::Configure {
                        retries: 3,
                        note: None
                    }
                );
                break;
            }
            OwnedDecodeProgress::NeedCapacity { .. } => panic!("scalar output capacity"),
            OwnedDecodeProgress::Failed { rejection, .. } => {
                panic!("a None field must be omitted, not sent as nil: {rejection:?}")
            }
        }
    }
}

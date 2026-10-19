//! Fixed-work direct classifier rows for the complete-role-preflight candidate.

use std::{convert::Infallible, env, hint::black_box};

use dreamvm_gc::{ProcessHeap, Rootset};
use dreamvm_messaging::{
    Delivery, OpenGenServerDelivery, OpenGenServerDeliveryProgress, classify,
    classify_open_gen_server,
};
use dreamvm_nif::{Decode, OwnedDecodeCapacityRequest, OwnedTerm};
use dreamvm_term::{
    AtomIndex, NodeIdentityReservation, Pid, PreparedTermBuildPlan, Ref, SchedulerTermLease,
    TermBuildRootMap, TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
};
use erly_symbols::{Atom, NodeName};

const OPERATIONS: u64 = 1_048_576;
const DIGEST_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const DIGEST_PRIME: u64 = 0x0000_0100_0000_01b3;

struct Fixture {
    _runtime: VmIdentityRuntimeOwner,
    _owner: TermDomainOwner,
    _lease: SchedulerTermLease,
}

fn materialize(domain: VmIdentityDomain, plan: PreparedTermBuildPlan) -> (OwnedTerm, Fixture) {
    let runtime = VmIdentityRuntimeOwner::new(domain);
    let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |atom| Ok::<AtomIndex, Infallible>(atom_registry::intern_atom(&atom)),
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    let source = heap
        .with_term_scope(|mut scope| scope.detach_owned_term(&lease, output))
        .unwrap();
    drop(heap);
    (
        source,
        Fixture {
            _runtime: runtime,
            _owner: owner,
            _lease: lease,
        },
    )
}

fn message_plan(tag: Option<&'static str>, call: Option<(Pid, Ref)>) -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let request_tag = builder.atom(Atom::known("request"))?;
        let request_value = builder.small(79)?;
        let request = builder.tuple(&[request_tag, request_value])?;
        let message = match (tag, call) {
            (Some("$gen_call"), Some((caller, reply_ref))) => {
                let tag = builder.atom(Atom::known("$gen_call"))?;
                let caller = builder.pid(caller)?;
                let reply_ref = builder.reference(reply_ref)?;
                let from = builder.tuple(&[caller, reply_ref])?;
                builder.tuple(&[tag, from, request])?
            }
            (Some("$gen_cast"), None) => {
                let tag = builder.atom(Atom::known("$gen_cast"))?;
                builder.tuple(&[tag, request])?
            }
            (None, None) => request,
            _ => unreachable!("bench input shape"),
        };
        builder.select_result(message)
    })
    .unwrap()
}

fn open_delivery(source: OwnedTerm) -> OpenGenServerDelivery {
    let mut session = classify_open_gen_server(source);
    loop {
        match session.resume(64) {
            OpenGenServerDeliveryProgress::Pending { session: next, .. } => session = next,
            OpenGenServerDeliveryProgress::NeedCapacity {
                session: next,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session = next.reserve_cursor_capacity(required),
            OpenGenServerDeliveryProgress::NeedCapacity { session: next, .. } => session = next,
            progress @ OpenGenServerDeliveryProgress::RoleSelectionFailed { .. } => {
                return match progress.retry_role_selection() {
                    OpenGenServerDeliveryProgress::Ready { delivery, .. } => delivery,
                    _ => panic!("open role selection retry failed"),
                };
            }
            OpenGenServerDeliveryProgress::Ready {
                delivery,
                retired_source,
                ..
            } => {
                drop(retired_source);
                return delivery;
            }
            OpenGenServerDeliveryProgress::Failed { .. } => panic!("open classification failed"),
        }
    }
}

fn typed_delivery<T: Decode>(source: OwnedTerm) -> Delivery<T> {
    let mut session = classify::<T>(source, dreamvm_messaging::KernelMask::EMPTY);
    loop {
        match session.resume(64) {
            dreamvm_messaging::SelectedDeliveryProgress::Pending { session: next, .. } => {
                session = next
            }
            dreamvm_messaging::SelectedDeliveryProgress::NeedCapacity {
                session: next,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session = next.reserve_cursor_capacity(required),
            dreamvm_messaging::SelectedDeliveryProgress::NeedCapacity { session: next, .. } => {
                session = next
            }
            progress @ dreamvm_messaging::SelectedDeliveryProgress::RoleSelectionFailed {
                ..
            } => {
                return match progress.retry_role_selection() {
                    dreamvm_messaging::SelectedDeliveryProgress::Ready { delivery, .. } => delivery,
                    _ => panic!("typed role selection retry failed"),
                };
            }
            dreamvm_messaging::SelectedDeliveryProgress::Ready {
                delivery,
                retired_source,
                ..
            } => {
                drop(retired_source);
                return delivery;
            }
            dreamvm_messaging::SelectedDeliveryProgress::Failed { .. } => {
                panic!("typed classification failed")
            }
        }
    }
}

fn run(row: &str, source: &OwnedTerm, mut classify_one: impl FnMut(OwnedTerm) -> u8) {
    let (mut calls, mut casts, mut infos, mut digest) = (0, 0, 0, DIGEST_OFFSET);
    for index in 0..OPERATIONS {
        let marker = classify_one(black_box(source).clone());
        match marker {
            1 => calls += 1,
            2 => casts += 1,
            3 => infos += 1,
            _ => {}
        }
        digest = digest.wrapping_mul(DIGEST_PRIME) ^ index.wrapping_add(u64::from(marker));
    }
    let failures = OPERATIONS - calls - casts - infos;
    assert_eq!(failures, 0, "classification mismatch for {row}");
    println!(
        "schema=dreamvm-messaging-direct-classifier:v1 row={row} operations={OPERATIONS} calls={calls} casts={casts} infos={infos} failures={failures}"
    );
    println!("work_digest=dreamvm-messaging-direct-classifier:v1:{row}:{OPERATIONS}:{digest:016x}");
}

fn call_fixture() -> (OwnedTerm, Fixture, Pid) {
    let domain = VmIdentityDomain::new();
    let incarnation = domain.begin_distribution_incarnation().unwrap();
    let mut reservation =
        NodeIdentityReservation::select(NodeName::parse("classifier@bench.test").unwrap(), 0);
    domain
        .activate_distribution(&incarnation, &mut reservation)
        .unwrap();
    drop(incarnation);
    let caller = domain.mint_pid(61, 0).unwrap();
    let reply_ref = domain.mint_ref_words(&[67, 71, 73]).unwrap();
    let (source, fixture) = materialize(
        domain,
        message_plan(Some("$gen_call"), Some((caller.clone(), reply_ref))),
    );
    (source, fixture, caller)
}

fn main() {
    match env::args()
        .nth(1)
        .as_deref()
        .expect("pass one classifier row")
    {
        "open-call" => {
            let (source, _fixture, caller) = call_fixture();
            run("open-call", &source, move |source| {
                match open_delivery(source) {
                    OpenGenServerDelivery::Call { msg, from } if from.caller() == &caller => {
                        drop(msg);
                        1
                    }
                    other => {
                        drop(other);
                        0
                    }
                }
            });
        }
        "typed-call" => {
            let (source, _fixture, caller) = call_fixture();
            run("typed-call", &source, move |source| {
                match typed_delivery::<(Atom, i64)>(source) {
                    Delivery::Call { msg, from }
                        if msg.0.as_str() == "request"
                            && msg.1 == 79
                            && from.caller() == &caller =>
                    {
                        1
                    }
                    other => {
                        drop(other);
                        0
                    }
                }
            });
        }
        "typed-cast" => {
            let (source, _fixture) = materialize(
                VmIdentityDomain::new(),
                message_plan(Some("$gen_cast"), None),
            );
            run("typed-cast", &source, |source| {
                match typed_delivery::<(Atom, i64)>(source) {
                    Delivery::Cast(msg) if msg.0.as_str() == "request" && msg.1 == 79 => 2,
                    other => {
                        drop(other);
                        0
                    }
                }
            });
        }
        "ordinary-info" => {
            let (source, _fixture) = materialize(VmIdentityDomain::new(), message_plan(None, None));
            run("ordinary-info", &source, |source| {
                match typed_delivery::<(Atom, i64)>(source) {
                    Delivery::Info(msg) if msg.0.as_str() == "request" && msg.1 == 79 => 3,
                    other => {
                        drop(other);
                        0
                    }
                }
            });
        }
        row => panic!(
            "unknown row {row:?}; expected open-call, typed-call, typed-cast, or ordinary-info"
        ),
    }
}

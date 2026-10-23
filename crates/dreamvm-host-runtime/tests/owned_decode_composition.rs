//! Typed replies retain nested resources and opaque values across calls.
#![cfg(feature = "beam")]

use std::sync::mpsc::channel;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use dreamvm_host_runtime::{
    HandleCall, NoMessage, Node, ProcessSpec, ServiceContext, ServiceSpec, ShutdownOutcome,
    TypedCallReply, TypedGenServer, Vm, VmConfig, calls,
};
use dreamvm_messaging::{Delivery, Request};
use dreamvm_nif::{
    Bytes, ConvError, Decode, DecodeCursor, DecodeEvent, DecodeProgress, Encode, EncodeSource,
    OwnedDecodeRejection, OwnedDecodeSession, OwnedTerm, Resource,
};
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(5);

fn atom(name: &str) -> Atom {
    Atom::known(name)
}

fn small(value: i64) -> OwnedTerm {
    OwnedTerm::portable_small(value).expect("test integer is a canonical immediate")
}

struct OutputRefusal;

impl Decode for OutputRefusal {
    type State = ();

    fn begin_decode() -> Self::State {}

    fn resume_decode(
        _state: &mut Self::State,
        _cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        DecodeProgress::NeedCapacity {
            work_charged: 1,
            additional: 1,
        }
    }
}

struct RefusingTaggedField(i64);

impl Encode for RefusingTaggedField {
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        self.0.encode(context)
    }
}

impl Decode for RefusingTaggedField {
    type State = ();

    fn begin_decode() -> Self::State {}

    fn resume_decode(
        _state: &mut Self::State,
        _cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        DecodeProgress::NeedCapacity {
            work_charged: 1,
            additional: 1,
        }
    }
}

struct RefusingCall(OwnedTerm);

impl Encode for RefusingCall {
    fn owned_role_count(&self) -> usize {
        self.0.owned_role_count()
    }

    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        self.0.encode(context)
    }
}

impl Request for RefusingCall {
    type Reply = OwnedTerm;
}

impl Decode for RefusingCall {
    type State = ();

    fn begin_decode() -> Self::State {}

    fn resume_decode(
        _state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        match cursor.next(false) {
            dreamvm_nif::DecodeCursorProgress::Value { work_charged } => {
                let tuple = matches!(
                    cursor.current().map(|value| value.event()),
                    Some(DecodeEvent::BeginTuple { arity: 1 })
                );
                cursor.consume();
                if tuple {
                    DecodeProgress::NeedCapacity {
                        work_charged,
                        additional: 1,
                    }
                } else {
                    DecodeProgress::Failed {
                        error: ConvError::wrong_type("one-tuple request", "term"),
                        work_charged,
                    }
                }
            }
            dreamvm_nif::DecodeCursorProgress::Pending { work_charged } => {
                DecodeProgress::Pending { work_charged }
            }
            dreamvm_nif::DecodeCursorProgress::NeedCapacity {
                work_charged,
                required,
            } => DecodeProgress::NeedCursorCapacity {
                work_charged,
                required,
            },
            dreamvm_nif::DecodeCursorProgress::Ready { work_charged } => DecodeProgress::Failed {
                error: ConvError::wrong_type("one-tuple request", "empty source"),
                work_charged,
            },
            dreamvm_nif::DecodeCursorProgress::Failed {
                rejection,
                work_charged,
            } => DecodeProgress::Rejected {
                rejection,
                work_charged,
            },
        }
    }
}

struct DecodeRejectionService;

impl HandleCall<RefusingCall> for DecodeRejectionService {
    fn handle_call(
        &mut self,
        _request: RefusingCall,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<OwnedTerm, Self> {
        TypedCallReply::StopNoReply {
            reason: OwnedTerm::portable_atom(atom("unexpected_typed_decode")),
        }
    }
}

impl TypedGenServer for DecodeRejectionService {
    type Calls = RefusingCall;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_call_decode_rejected(
        &mut self,
        request: OwnedTerm,
        rejection: OwnedDecodeRejection,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<OwnedTerm, Self> {
        assert!(matches!(rejection, OwnedDecodeRejection::Storage));
        let (source, (value,)) = OwnedDecodeSession::<(i64,)>::drive(request.clone(), 32)
            .expect("the rejected request remains usable by another decoder");
        drop(source);
        assert_eq!(value, 91);
        TypedCallReply::Reply(OwnedTerm::portable_atom(atom("storage_refusal_handled")))
    }

    fn handle_foreign_call(
        &mut self,
        request: OwnedTerm,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<OwnedTerm, Self> {
        assert_eq!(
            request.as_portable_atom().map(Atom::as_str),
            Some("typed_mismatch")
        );
        TypedCallReply::Reply(OwnedTerm::portable_atom(atom("typed_mismatch_foreign")))
    }
}

fn assert_exactly_equal(node: &Node, left: OwnedTerm, right: OwnedTerm) {
    let result = node
        .eval_selected_sources_blocking(
            "erlang",
            "=:=",
            vec![
                EncodeSource::from_owned(left),
                EncodeSource::from_owned(right),
            ],
            TIMEOUT,
        )
        .expect("compare retained values with BEAM exact equality");
    assert_eq!(result.as_portable_atom().map(Atom::as_str), Some("true"));
}

struct DropProbe {
    drops: Arc<AtomicUsize>,
    value: i64,
}

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Encode, Decode)]
#[term(tuple)]
struct CompositionReply {
    resource: Resource<DropProbe>,
    opaque: OwnedTerm,
    small_compound_sibling: OwnedTerm,
    large_sibling: OwnedTerm,
}

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(CompositionReply)]
struct GetComposition;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(CompositionReply)]
struct EchoComposition(CompositionReply);

struct CompositionService {
    resource: Resource<DropProbe>,
    opaque: OwnedTerm,
    small_compound_sibling: OwnedTerm,
    large_sibling: OwnedTerm,
}

#[derive(Encode, Decode, Request)]
#[term(tag = "refusing_tag")]
#[reply(i64)]
struct RefusingTaggedCall(RefusingTaggedField);

#[derive(Encode, Decode, Request)]
#[term(tag = "accepted_tag")]
#[reply(i64)]
struct AcceptedTaggedCall(i64);

struct TaggedCallService;

impl TypedGenServer for TaggedCallService {
    type Calls = calls![RefusingTaggedCall, AcceptedTaggedCall];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<RefusingTaggedCall> for TaggedCallService {
    fn handle_call(
        &mut self,
        _request: RefusingTaggedCall,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        TypedCallReply::Reply(-1)
    }
}

impl HandleCall<AcceptedTaggedCall> for TaggedCallService {
    fn handle_call(
        &mut self,
        request: AcceptedTaggedCall,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        TypedCallReply::Reply(request.0)
    }
}

impl TypedGenServer for CompositionService {
    type Calls = calls![GetComposition, EchoComposition];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<GetComposition> for CompositionService {
    fn handle_call(
        &mut self,
        _request: GetComposition,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CompositionReply, Self> {
        TypedCallReply::Reply(CompositionReply {
            resource: self.resource.clone(),
            opaque: self.opaque.clone(),
            small_compound_sibling: self.small_compound_sibling.clone(),
            large_sibling: self.large_sibling.clone(),
        })
    }
}

impl HandleCall<EchoComposition> for CompositionService {
    fn handle_call(
        &mut self,
        request: EchoComposition,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CompositionReply, Self> {
        TypedCallReply::Reply(request.0)
    }
}

#[test]
fn typed_call_retains_and_reuses_nested_owned_values() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("embedded BEAM runtime starts");
    let node = vm.node().clone();

    let nested_resource_drops = Arc::new(AtomicUsize::new(0));
    let nested_resource = Resource::new_unregistered(DropProbe {
        drops: Arc::clone(&nested_resource_drops),
        value: 29,
    });
    let nested_resource_term = node
        .eval_selected_sources_blocking(
            "erlang",
            "hd",
            vec![EncodeSource::from_owned(vec![nested_resource])],
            TIMEOUT,
        )
        .expect("detach a resource term for the opaque map");

    let mut pairs = Vec::with_capacity(2_050);
    for value in 0..2_048 {
        pairs.push((small(value), small(value + 1)));
    }
    pairs.push((
        OwnedTerm::portable_atom(atom("nested_resource")),
        nested_resource_term,
    ));
    let predicate = node
        .eval_selected_sources_blocking(
            "erlang",
            "make_fun",
            vec![
                EncodeSource::from_owned(atom("erlang")),
                EncodeSource::from_owned(atom("is_atom")),
                EncodeSource::from_owned(1_i64),
            ],
            TIMEOUT,
        )
        .expect("build an external fun for the retained map");
    pairs.push((OwnedTerm::portable_atom(atom("predicate")), predicate));
    let opaque = node
        .eval_selected_sources_blocking(
            "maps",
            "from_list",
            vec![EncodeSource::from_owned(pairs)],
            TIMEOUT,
        )
        .expect("build a large opaque map with a resource value");
    let expected_opaque = opaque.clone();

    let large_sibling = node
        .eval_selected_sources_blocking(
            "erlang",
            "hd",
            vec![EncodeSource::from_owned(vec![Bytes::from(vec![
                0xA5;
                65_536
            ])])],
            TIMEOUT,
        )
        .expect("detach a large binary sibling");
    let small_compound_sibling = node
        .eval_selected_sources_blocking(
            "erlang",
            "hd",
            vec![EncodeSource::from_owned(vec![(OwnedTerm::portable_atom(
                atom("small_sibling"),
            ),)])],
            TIMEOUT,
        )
        .expect("detach a small one-field tuple sibling");

    let reply_resource_drops = Arc::new(AtomicUsize::new(0));
    let resource = Resource::new_unregistered(DropProbe {
        drops: Arc::clone(&reply_resource_drops),
        value: 73,
    });
    let process = node
        .spawn_service_blocking(ServiceSpec::typed(move || CompositionService {
            resource: resource.clone(),
            opaque: opaque.clone(),
            small_compound_sibling: small_compound_sibling.clone(),
            large_sibling: large_sibling.clone(),
        }))
        .expect("typed service starts");

    let first = process
        .call_blocking(GetComposition, TIMEOUT)
        .expect("decode resource and opaque map fields from a typed reply");
    assert_eq!(
        first
            .resource
            .with_value(|probe| probe.value)
            .expect("reply resource remains open"),
        73
    );
    assert_exactly_equal(&node, first.opaque.clone(), expected_opaque.clone());
    drop(expected_opaque);

    let expected_echo = first.opaque.clone();
    let echoed = process
        .call_blocking(EchoComposition(first), TIMEOUT)
        .expect("re-encode and decode the retained fields through another call");
    assert_exactly_equal(&node, echoed.opaque.clone(), expected_echo.clone());
    drop(expected_echo);
    let predicate = node
        .eval_selected_sources_blocking(
            "maps",
            "get",
            vec![
                EncodeSource::from_owned(atom("predicate")),
                EncodeSource::from_owned(echoed.opaque.clone()),
            ],
            TIMEOUT,
        )
        .expect("select the fun from the echoed opaque map");
    let predicate_result = node
        .eval_selected_sources_blocking(
            "erlang",
            "apply",
            vec![
                EncodeSource::from_owned(predicate),
                EncodeSource::from_owned(vec![OwnedTerm::portable_atom(atom("retained_fun"))]),
            ],
            TIMEOUT,
        )
        .expect("invoke the retained map fun after the typed echo");
    assert_eq!(
        predicate_result.as_portable_atom().map(Atom::as_str),
        Some("true")
    );
    let small_child = node
        .eval_selected_sources_blocking(
            "erlang",
            "element",
            vec![
                EncodeSource::from_owned(small(1)),
                EncodeSource::from_owned(echoed.small_compound_sibling.clone()),
            ],
            TIMEOUT,
        )
        .expect("read the atom inside the retained one-field tuple");
    assert_eq!(
        small_child.as_portable_atom().map(Atom::as_str),
        Some("small_sibling")
    );
    assert_eq!(reply_resource_drops.load(Ordering::SeqCst), 0);
    assert_eq!(nested_resource_drops.load(Ordering::SeqCst), 0);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(reply_resource_drops.load(Ordering::SeqCst), 0);
    assert_eq!(nested_resource_drops.load(Ordering::SeqCst), 0);

    let CompositionReply {
        resource,
        opaque,
        small_compound_sibling,
        large_sibling,
    } = echoed;
    drop((resource, opaque, large_sibling));
    assert_eq!(
        reply_resource_drops.load(Ordering::SeqCst),
        0,
        "a small compound sibling keeps its original reply backing alive"
    );
    assert_eq!(
        nested_resource_drops.load(Ordering::SeqCst),
        0,
        "the opaque map's backing remains owned through the small compound sibling"
    );
    drop(small_compound_sibling);
    assert_eq!(reply_resource_drops.load(Ordering::SeqCst), 1);
    assert_eq!(nested_resource_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn typed_service_distinguishes_decode_refusal_from_protocol_mismatch() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("embedded BEAM runtime starts");
    let node = vm.node().clone();
    let service = node
        .spawn_service_blocking(ServiceSpec::typed(|| DecodeRejectionService))
        .expect("spawn typed decoder-refusal service");
    let tuple = node
        .eval_selected_sources_blocking(
            "erlang",
            "make_tuple",
            vec![
                EncodeSource::from_owned(1_i64),
                EncodeSource::from_owned(91_i64),
            ],
            TIMEOUT,
        )
        .expect("build a one-tuple request");

    let rejected = service
        .call_blocking(RefusingCall(tuple), TIMEOUT)
        .expect("the rejection callback retains and replies through the call");
    assert_eq!(
        rejected.as_portable_atom().map(Atom::as_str),
        Some("storage_refusal_handled")
    );

    let foreign = service
        .call_blocking(
            RefusingCall(OwnedTerm::portable_atom(atom("typed_mismatch"))),
            TIMEOUT,
        )
        .expect("a typed mismatch still reaches the foreign-call handler");
    assert_eq!(
        foreign.as_portable_atom().map(Atom::as_str),
        Some("typed_mismatch_foreign")
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn tuple_struct_call_alternatives_check_tag_before_refusing_fields() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("embedded BEAM runtime starts");
    let node = vm.node().clone();
    let service = node
        .spawn_service_blocking(ServiceSpec::typed(|| TaggedCallService))
        .expect("spawn tagged call-set service");

    let reply = service
        .call_blocking(AcceptedTaggedCall(57), TIMEOUT)
        .expect("the matching tagged alternative handles the call");
    assert_eq!(reply.as_portable_small(), Some(57));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn fiber_receive_returns_typed_output_refusal_and_keeps_next_receive_live() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("embedded BEAM runtime starts");
    let node = vm.node().clone();
    let (result_tx, result_rx) = channel();
    let process = node
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let first = match fiber.recv::<OutputRefusal>() {
                Delivery::DecodeRejected {
                    source,
                    rejection: OwnedDecodeRejection::Storage,
                } if source.as_portable_atom().map(Atom::as_str)
                    == Some("reject_fiber_message") =>
                {
                    true
                }
                _ => false,
            };
            let second = matches!(fiber.recv::<u64>(), Delivery::Info(47));
            result_tx
                .send((first, second))
                .expect("test receiver stays open");
            Ok(())
        }))
        .expect("spawn fiber receiver");

    process
        .send_blocking(atom("reject_fiber_message"))
        .expect("send the message whose decoder refuses output storage");
    process
        .send_blocking(47_u64)
        .expect("send the following message");
    assert_eq!(
        result_rx
            .recv_timeout(TIMEOUT)
            .expect("fiber returns from the refused decode and receives again"),
        (true, true)
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn task_bridge_receive_returns_typed_output_refusal_and_keeps_context_live() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("embedded BEAM runtime starts");
    let node = vm.node().clone();
    let (result_tx, result_rx) = channel();
    let process = node
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            context.ready();
            let first = match context.recv::<OutputRefusal>().await {
                Some(Delivery::DecodeRejected {
                    source,
                    rejection: OwnedDecodeRejection::Storage,
                }) if source.as_portable_atom().map(Atom::as_str)
                    == Some("reject_task_bridge_message") =>
                {
                    true
                }
                _ => false,
            };
            let second = matches!(context.recv::<u64>().await, Some(Delivery::Info(53)));
            result_tx
                .send((first, second))
                .expect("test receiver stays open");
            Ok(())
        }))
        .expect("spawn TaskBridge receiver");

    process
        .send_blocking(atom("reject_task_bridge_message"))
        .expect("send the message whose decoder refuses output storage");
    process
        .send_blocking(53_u64)
        .expect("send the following message");
    assert_eq!(
        result_rx
            .recv_timeout(TIMEOUT)
            .expect("TaskBridge returns from the refused decode and receives again"),
        (true, true)
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

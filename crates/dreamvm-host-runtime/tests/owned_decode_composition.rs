//! Typed replies retain nested resources and opaque values across calls.
#![cfg(feature = "beam")]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use dreamvm_host_runtime::{
    HandleCall, NoMessage, Node, ServiceContext, ServiceSpec, ShutdownOutcome, TypedCallReply,
    TypedGenServer, Vm, VmConfig, calls,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Bytes, Decode, Encode, EncodeSource, OwnedTerm, Resource};
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(5);

fn atom(name: &str) -> Atom {
    Atom::known(name)
}

fn small(value: i64) -> OwnedTerm {
    OwnedTerm::portable_small(value).expect("test integer is a canonical immediate")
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

    let mut pairs = Vec::with_capacity(2_049);
    for value in 0..2_048 {
        pairs.push((small(value), small(value + 1)));
    }
    pairs.push((
        OwnedTerm::portable_atom(atom("nested_resource")),
        nested_resource_term,
    ));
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
    let small_child = node
        .eval_selected_sources_blocking(
            "erlang",
            "element",
            vec![EncodeSource::from_owned(vec![
                small(1),
                echoed.small_compound_sibling.clone(),
            ])],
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

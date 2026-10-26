//! Unit and integration tests for dreamvm-nif.

use core::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_bif_traits::{
    FunKind, NifCallTermDocument, TermDocument, TermDocumentParts, TermFunHeader, TermNode,
    TermNodeId, TermNodeKind,
};
use dreamvm_gc::{ProcessHeap, Rootset};
use dreamvm_term::{
    AtomIndex, BuiltTerm, MagicPayload, OwnedTermVisitCursorCapacityRejection,
    PreparedTermBuildPlan, RegionSetTermBuildRejection, SchedulerTermLease, TermBuildRootMap,
    TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
};
use erly_symbols::Atom;

use super::*;

#[cfg(feature = "derive")]
#[derive(Encode)]
#[term(tuple)]
struct SelectedEnvelope {
    sequence: u64,
    payload: OwnedTerm,
}

struct SelectedCanonicalMap;

impl Encode for SelectedCanonicalMap {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let first_key = context.atom(Atom::known("zeta"))?;
        let first_value = context.signed(1)?;
        let second_key = context.atom(Atom::known("alpha"))?;
        let second_value = context.signed(2)?;
        context.canonical_map(
            &[(first_key, first_value), (second_key, second_value)],
            CanonicalMapBuildBudget::new(2, 8, usize::MAX, usize::MAX),
        )
    }
}

struct ImpossibleRoles;

impl Encode for ImpossibleRoles {
    fn owned_role_count(&self) -> usize {
        usize::MAX
    }

    fn encode<'build>(
        &self,
        _context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        unreachable!("impossible exact role storage rejects before plan construction")
    }
}

struct RejectedSource(Arc<AtomicUsize>);

impl Encode for RejectedSource {
    fn owned_role_count(&self) -> usize {
        usize::MAX
    }

    fn encode<'build>(
        &self,
        _context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        unreachable!("impossible role storage rejects before encoding")
    }
}

impl Drop for RejectedSource {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn off_thread_source_is_send_and_returns_exact_rejected_value() {
    fn assert_send<T: Send>() {}
    assert_send::<EncodeSource>();

    let drops = Arc::new(AtomicUsize::new(0));
    let failure = EncodeSource::from_owned(RejectedSource(Arc::clone(&drops)))
        .seal()
        .expect_err("impossible role storage rejects the typed source");
    let (source, formed_roles) = failure.into_parts();
    assert!(source.is::<RejectedSource>());
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(formed_roles);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(source);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[cfg(feature = "derive")]
#[derive(Decode)]
#[term(tuple)]
#[allow(dead_code)]
struct SelectedDecodeEnvelope {
    sequence: u64,
    enabled: bool,
}

#[cfg(feature = "derive")]
#[derive(Decode)]
#[allow(dead_code)]
struct SelectedMapEnvelope {
    sequence: u64,
    enabled: bool,
    optional: Option<u32>,
}

#[cfg(feature = "derive")]
#[derive(Debug, PartialEq, Eq, Decode)]
enum SelectedProtocol {
    Stop,
    Ping(u64),
    #[term(tuple)]
    Status {
        sequence: u64,
        enabled: bool,
    },
}

#[cfg(feature = "derive")]
fn assert_selected_decode<T: Decode>() {}

struct OwnedFixture {
    _runtime: VmIdentityRuntimeOwner,
    _owner: TermDomainOwner,
    _lease: SchedulerTermLease,
}

fn materialize_in_domain(
    plan: PreparedTermBuildPlan,
    identity_domain: VmIdentityDomain,
    heap_capacity: Option<usize>,
) -> (OwnedTerm, OwnedFixture) {
    let runtime = VmIdentityRuntimeOwner::new(identity_domain);
    let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = match heap_capacity {
        Some(capacity) => ProcessHeap::with_capacity_in_term_domain(&lease, capacity).unwrap(),
        None => ProcessHeap::new_in_term_domain(&lease).unwrap(),
    };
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
    let mut detach_retirement = None;
    let detached = heap.with_term_scope(|mut scope| {
        scope.detach_owned_term(&lease, output, &mut detach_retirement)
    });
    drop(heap);
    if let Some(cancellation) = detach_retirement {
        cancellation
            .retire()
            .expect("materialized term detach cancellation retires");
    }
    let owned = detached
        .result
        .expect("materialized term detaches into immutable ownership");
    (
        owned,
        OwnedFixture {
            _runtime: runtime,
            _owner: owner,
            _lease: lease,
        },
    )
}

fn materialize(plan: PreparedTermBuildPlan) -> (OwnedTerm, OwnedFixture) {
    materialize_in_domain(plan, VmIdentityDomain::new(), None)
}

fn materialize_value<T: Encode>(value: T) -> (OwnedTerm, OwnedFixture) {
    let recipe = EncodeRecipe::try_from_owned(value)
        .unwrap_or_else(|_| panic!("prepare owned source recipe"));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    materialize(plan)
}

fn pull_cursor_event(cursor: &mut DecodeCursor) -> usize {
    let mut work_charged = 0;
    loop {
        match cursor.next(false) {
            DecodeCursorProgress::Value { work_charged: work } => {
                return work_charged + work;
            }
            DecodeCursorProgress::Pending { work_charged: work } => {
                work_charged += work;
            }
            DecodeCursorProgress::NeedCapacity {
                work_charged: work,
                required,
            } => {
                work_charged += work;
                cursor
                    .reserve_capacity(required)
                    .unwrap_or_else(|_| panic!("reserve cursor traversal work"));
            }
            DecodeCursorProgress::Ready { .. } => panic!("expected a source event"),
            DecodeCursorProgress::Failed { rejection, .. } => {
                panic!("source cursor rejected: {rejection:?}")
            }
        }
    }
}

fn skip_first_tuple_value<T: Encode>(
    value: T,
    expected_root: impl FnOnce(&DecodeEvent) -> bool,
) -> usize {
    let (source, _fixture) = materialize_value((value, 43_i64));
    let mut cursor = DecodeCursor::new(source);
    let mut work_charged = pull_cursor_event(&mut cursor);
    assert!(matches!(
        cursor.current().map(DecodeCursorValue::event),
        Some(DecodeEvent::BeginTuple { arity: 2 })
    ));
    cursor.consume();

    work_charged += pull_cursor_event(&mut cursor);
    assert!(expected_root(
        cursor.current().expect("first tuple field event").event()
    ));

    let mut skip = DecodeSkipState::default();
    loop {
        match cursor.skip_value(&mut skip, 1) {
            DecodeCursorProgress::Ready { work_charged: work } => {
                work_charged += work;
                break;
            }
            DecodeCursorProgress::Pending { work_charged: work } => {
                work_charged += work;
            }
            DecodeCursorProgress::NeedCapacity {
                work_charged: work,
                required,
            } => {
                work_charged += work;
                cursor
                    .reserve_capacity(required)
                    .unwrap_or_else(|_| panic!("reserve cursor traversal work"));
            }
            DecodeCursorProgress::Value { .. } => panic!("skipping consumes one value"),
            DecodeCursorProgress::Failed { rejection, .. } => {
                panic!("skip rejected: {rejection:?}")
            }
        }
    }

    work_charged += pull_cursor_event(&mut cursor);
    assert!(matches!(
        cursor.current().map(DecodeCursorValue::event),
        Some(DecodeEvent::Small(43))
    ));
    cursor.consume();
    work_charged
}

#[test]
fn selected_option_codec_distinguishes_nil_atom_from_empty_list() {
    for expected in [None, Some(Vec::<u8>::new()), Some(vec![7])] {
        let recipe = EncodeRecipe::try_from_owned(expected.clone())
            .unwrap_or_else(|_| panic!("optional list recipe"));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (source, _fixture) = materialize(plan);
        let (_, document) = project_document(OwnedTermDocumentSession::new(source.clone()));
        match &expected {
            None => assert!(matches!(
                document.kind(document.root()),
                Some(NodeKind::Atom(value)) if value.as_str() == "nil"
            )),
            Some(values) if values.is_empty() => assert!(matches!(
                document.kind(document.root()),
                Some(NodeKind::Nil)
            )),
            Some(_) => {}
        }
        let (_, actual) = drive::<Option<Vec<u8>>>(OwnedDecodeSession::new(source));
        assert_eq!(actual, expected);
    }
}

#[test]
fn selected_machine_integer_codec_round_trips_canonical_full_ranges() {
    for expected in [
        i64::MIN,
        -(1i64 << 60) - 1,
        -(1i64 << 60),
        (1i64 << 60) - 1,
        1i64 << 60,
        i64::MAX,
    ] {
        let recipe = EncodeRecipe::try_from_owned(expected)
            .unwrap_or_else(|_| panic!("signed integer recipe"));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (source, _fixture) = materialize(plan);
        let (_, actual) = drive::<i64>(OwnedDecodeSession::new(source));
        assert_eq!(actual, expected);
    }
    let recipe = EncodeRecipe::try_from_owned(u64::MAX)
        .unwrap_or_else(|_| panic!("unsigned integer recipe"));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (source, _fixture) = materialize(plan);
    let (_, actual) = drive::<u64>(OwnedDecodeSession::new(source));
    assert_eq!(actual, u64::MAX);
}

#[test]
fn selected_machine_integer_decode_rejects_values_outside_target_range() {
    for value in [
        BigInt::from(i64::MAX) + 1u8,
        BigInt::from(i64::MIN) - 1u8,
        BigInt::from(1u8) << 128,
    ] {
        let recipe = EncodeRecipe::try_from_owned(value)
            .unwrap_or_else(|_| panic!("out-of-range integer recipe"));
        let (roles, plan) = recipe.into_parts();
        assert!(roles.is_empty());
        let (source, _fixture) = materialize(plan);
        assert!(matches!(
            OwnedDecodeSession::<i64>::drive(source, 1),
            Err((_, OwnedDecodeRejection::Typed(_)))
        ));
    }
    let source = OwnedTerm::portable_small(-1).expect("negative canonical immediate");
    assert!(matches!(
        OwnedDecodeSession::<u64>::drive(source, 1),
        Err((_, OwnedDecodeRejection::Typed(_)))
    ));
}

#[test]
fn beam_exception_display_preserves_compound_reason_semantics() {
    let source = Arc::new(NifCallTermDocument::map(vec![(
        Arc::new(NifCallTermDocument::Atom(Atom::known("bad value"))),
        Arc::new(NifCallTermDocument::cons(
            Arc::new(NifCallTermDocument::Integer(7_u8.into())),
            Arc::new(NifCallTermDocument::Nil),
        )),
    )]));
    let recipe = EncodeRecipe::try_from_owned(source)
        .unwrap_or_else(|_| panic!("compound exception recipe"));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (reason, _fixture) = materialize(plan);
    let exception = BeamException {
        class: ExceptionClass::Error,
        reason,
        stacktrace: OwnedTerm::portable_nil(),
    };
    assert_eq!(exception.to_string(), "error:#{'bad value'=>[7|[]]}");
    assert_eq!(exception.to_string(), "error:#{'bad value'=>[7|[]]}");
}

#[test]
fn selected_resource_codec_keeps_one_exact_allocation_and_typed_rejection() {
    struct Tracked(Arc<AtomicUsize>);

    impl Drop for Tracked {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    let source = Resource::new_unregistered(Tracked(Arc::clone(&drops)));
    let expected = source.as_resource_ref();
    let recipe = EncodeRecipe::try_from_borrowed(&source)
        .unwrap_or_else(|_| panic!("resource encodes into a selected plan"));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty(), "resource owns no imported term roles");
    let (owned, fixture) = materialize(plan);
    let projected = owned
        .as_resource_ref()
        .expect("sealed resource root validates")
        .expect("root is a resource");
    assert!(projected.ptr_eq(&expected));

    let (owned, decoded) = drive::<Resource<Tracked>>(OwnedDecodeSession::new(owned));
    assert!(decoded.as_resource_ref().ptr_eq(&expected));
    assert!(
        decoded
            .with_value(|value| Arc::ptr_eq(&value.0, &drops))
            .unwrap()
    );

    let original = owned.clone();
    let mut mismatch = OwnedDecodeSession::<Resource<u64>>::new(owned.clone());
    let mut work = 0;
    let mut slices = 0;
    let rejected = loop {
        slices += 1;
        assert!(slices <= 32, "resource mismatch must stay bounded");
        match mismatch.resume(1) {
            OwnedDecodeProgress::Pending {
                session,
                work_charged,
            } => {
                assert!(work_charged <= 1);
                work += work_charged;
                mismatch = session;
            }
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                work_charged,
            } => {
                assert!(work_charged <= 1);
                work += work_charged;
                mismatch = session
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|failure| failure.session);
            }
            OwnedDecodeProgress::Failed {
                source,
                rejection: OwnedDecodeRejection::Typed(error),
                work_charged,
            } => {
                assert!(work_charged <= 1);
                work += work_charged;
                assert_eq!(
                    error,
                    ConvError::wrong_type(std::any::type_name::<u64>(), "resource")
                );
                assert!(source.has_same_retained_root(&original));
                break source;
            }
            OwnedDecodeProgress::NeedCapacity { .. } => {
                panic!("resource mismatch does not allocate decoder output")
            }
            OwnedDecodeProgress::Ready { .. } => {
                panic!("a different resource type must reject")
            }
            OwnedDecodeProgress::Failed { rejection, .. } => {
                panic!("resource mismatch must be typed, got {rejection:?}")
            }
        }
    };
    drop(original);
    assert!(work > 0 && work <= 32);
    let (retry_source, retried) = drive::<Resource<Tracked>>(OwnedDecodeSession::new(rejected));
    assert!(retried.as_resource_ref().ptr_eq(&expected));
    drop((retry_source, retried));
    let inline = OwnedTerm::portable_small(7).unwrap();
    let mut nonresource = OwnedDecodeSession::<Resource<Tracked>>::new(inline);
    let mut work = 0;
    let mut slices = 0;
    let rejected = loop {
        slices += 1;
        assert!(slices <= 32, "non-resource mismatch must stay bounded");
        match nonresource.resume(1) {
            OwnedDecodeProgress::Pending {
                session,
                work_charged,
            } => {
                assert!(work_charged <= 1);
                work += work_charged;
                nonresource = session;
            }
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                work_charged,
            } => {
                assert!(work_charged <= 1);
                work += work_charged;
                nonresource = session
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|failure| failure.session);
            }
            OwnedDecodeProgress::Failed {
                source,
                rejection: OwnedDecodeRejection::Typed(error),
                work_charged,
            } => {
                assert!(work_charged <= 1);
                work += work_charged;
                assert_eq!(
                    error,
                    ConvError::wrong_type(std::any::type_name::<Tracked>(), "other")
                );
                assert_eq!(source.as_portable_small(), Some(7));
                break source;
            }
            OwnedDecodeProgress::NeedCapacity { .. } => {
                panic!("resource mismatch does not allocate decoder output")
            }
            OwnedDecodeProgress::Ready { .. } => {
                panic!("a non-resource term must reject")
            }
            OwnedDecodeProgress::Failed { rejection, .. } => {
                panic!("non-resource mismatch must be typed, got {rejection:?}")
            }
        }
    };
    assert!(work > 0 && work <= 32);
    let (_retry_source, recovered) = drive::<i64>(OwnedDecodeSession::new(rejected));
    assert_eq!(recovered, 7);

    drop(projected);
    drop(expected);
    drop(source);
    drop(decoded);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(owned);
    drop(fixture);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn nested_tuple_decode_charges_no_more_than_one_unit_per_slice() {
    let (source, _fixture) = materialize_value(((1_i64, (2_i64, 3_i64)), 4_i64));
    let mut session = OwnedDecodeSession::<((i64, (i64, i64)), i64)>::new(source);
    let mut slices = 0;
    let mut total_work = 0;
    loop {
        slices += 1;
        assert!(slices <= 64, "nested tuple decode must stay bounded");
        match session.resume(1) {
            OwnedDecodeProgress::Pending {
                session: next,
                work_charged,
            } => {
                assert!(work_charged <= 1);
                total_work += work_charged;
                session = next;
            }
            OwnedDecodeProgress::NeedCapacity {
                session: next,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                work_charged,
            } => {
                assert!(work_charged <= 1);
                total_work += work_charged;
                session = next
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|failure| failure.session);
            }
            OwnedDecodeProgress::Ready {
                value,
                work_charged,
                ..
            } => {
                assert!(work_charged <= 1);
                total_work += work_charged;
                assert_eq!(value, ((1, (2, 3)), 4));
                break;
            }
            OwnedDecodeProgress::NeedCapacity { work_charged, .. } => {
                assert!(work_charged <= 1);
                panic!("nested tuple decoding needs no output storage")
            }
            OwnedDecodeProgress::Failed {
                rejection,
                work_charged,
                ..
            } => {
                assert!(work_charged <= 1);
                panic!("nested tuple decode failed: {rejection:?}")
            }
        }
    }
    assert!(total_work > 0 && total_work <= 64);
}

fn local_fun_callback_document(
    identity_domain: &VmIdentityDomain,
    tuple_depth: usize,
) -> Arc<NifCallTermDocument> {
    let fun_node = tuple_depth;
    let value_node = fun_node + 1;
    let mut nodes = Vec::new();
    nodes.reserve_exact(tuple_depth + 2);
    for index in 0..tuple_depth {
        nodes.push(TermNode {
            kind: TermNodeKind::Tuple { arity: 1 },
            parent: index.checked_sub(1).map(TermNodeId),
            first_child: Some(TermNodeId(index + 1)),
            last_child: Some(TermNodeId(index + 1)),
            next_sibling: None,
        });
    }
    nodes.push(TermNode {
        kind: TermNodeKind::Fun(TermFunHeader {
            kind: FunKind::Local,
            module: Atom::known("callback_fun"),
            function: Atom::known("callback_fun"),
            arity: 1,
            fun_label: u32::MAX,
            index: 11,
            old_index: 13,
            old_uniq: 17,
            new_uniq: Some([7; 16]),
            creator: Some(
                identity_domain
                    .mint_pid(0, 0)
                    .expect("the callback VM has an init pid"),
            ),
            env_len: 1,
        }),
        parent: tuple_depth.checked_sub(1).map(TermNodeId),
        first_child: Some(TermNodeId(value_node)),
        last_child: Some(TermNodeId(value_node)),
        next_sibling: None,
    });
    nodes.push(TermNode {
        kind: TermNodeKind::Small(7),
        parent: Some(TermNodeId(fun_node)),
        first_child: None,
        last_child: None,
        next_sibling: None,
    });
    let document = Arc::new(TermDocument::from_bounded_visit(TermDocumentParts {
        nodes,
        root: TermNodeId(0),
        limbs: Vec::new(),
        bytes: Vec::new(),
        native_field_names: Vec::new(),
    }));
    Arc::new(NifCallTermDocument::Bounded {
        node: document.root(),
        document,
    })
}

fn assert_projected_local_fun(
    projected: &TermDocument,
    node: NodeId,
    expected_creator: &dreamvm_term::Pid,
) {
    let NodeKind::Fun(header) = projected.kind(node).expect("local fun node") else {
        panic!("materialized callback node must remain a local fun")
    };
    assert_eq!(header.kind, FunKind::Local);
    assert_eq!(header.module.as_str(), "callback_fun");
    assert_eq!(header.function.as_str(), "callback_fun");
    assert_eq!(header.arity, 1);
    assert_eq!(header.fun_label, u32::MAX);
    assert_eq!(header.index, 11);
    assert_eq!(header.old_index, 13);
    assert_eq!(header.old_uniq, 17);
    assert_eq!(header.new_uniq, Some([7; 16]));
    assert_eq!(header.creator.as_ref(), Some(expected_creator));
    assert_eq!(header.env_len, 1);
    let value = projected.child_at(node, 0).expect("one captured value");
    assert_eq!(projected.kind(value), Some(&NodeKind::Small(7)));
}

fn drive<T: Decode>(session: OwnedDecodeSession<T>) -> (OwnedTerm, T) {
    OwnedDecodeSession::<T>::drive(session.into_source(), 2)
        .unwrap_or_else(|(_, rejection)| panic!("selected decode rejected: {rejection:?}"))
}

fn project_document(mut session: OwnedTermDocumentSession) -> (OwnedTerm, TermDocument) {
    loop {
        match session.resume(4) {
            OwnedTermDocumentProgress::Pending {
                session: pending, ..
            } => session = pending,
            OwnedTermDocumentProgress::NeedCapacity {
                session: pending,
                request: OwnedTermDocumentCapacityRequest::CursorWork(required),
                ..
            } => {
                session = pending
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|failure| failure.session);
            }
            OwnedTermDocumentProgress::NeedCapacity {
                session: pending, ..
            } => session = pending,
            OwnedTermDocumentProgress::Ready {
                source, document, ..
            } => return (source, document),
            OwnedTermDocumentProgress::Failed { rejection, .. } => {
                panic!("callback document rejected: {rejection:?}")
            }
        }
    }
}

fn project_semantic_document(
    mut session: SemanticTermDocumentSession,
) -> (
    SemanticTermDocumentSource,
    SemanticTermDocument,
    usize,
    usize,
) {
    let mut slices = 0usize;
    let mut cursor_reservations = 0usize;
    loop {
        slices = slices.saturating_add(1);
        match session.resume() {
            SemanticTermDocumentProgress::Pending {
                session: pending, ..
            } => session = pending,
            SemanticTermDocumentProgress::NeedCapacity {
                session: pending,
                request: OwnedTermDocumentCapacityRequest::CursorWork(required),
                ..
            } => {
                cursor_reservations = cursor_reservations.saturating_add(1);
                session = pending
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|failure| failure.session);
            }
            SemanticTermDocumentProgress::NeedCapacity {
                session: pending, ..
            } => session = pending,
            SemanticTermDocumentProgress::Ready {
                source, document, ..
            } => return (source, document, slices, cursor_reservations),
            SemanticTermDocumentProgress::Failed { rejection, .. } => {
                panic!("semantic document rejected: {rejection:?}")
            }
        }
    }
}

fn unordered_callback_map() -> Arc<NifCallTermDocument> {
    let document = Arc::new(TermDocument::from_bounded_visit(TermDocumentParts {
        nodes: vec![
            TermNode {
                kind: TermNodeKind::Map { pair_count: 2 },
                parent: None,
                first_child: Some(TermNodeId(1)),
                last_child: Some(TermNodeId(4)),
                next_sibling: None,
            },
            TermNode {
                kind: TermNodeKind::Atom(Atom::known("zeta")),
                parent: Some(TermNodeId(0)),
                first_child: None,
                last_child: None,
                next_sibling: Some(TermNodeId(2)),
            },
            TermNode {
                kind: TermNodeKind::Small(1),
                parent: Some(TermNodeId(0)),
                first_child: None,
                last_child: None,
                next_sibling: Some(TermNodeId(3)),
            },
            TermNode {
                kind: TermNodeKind::Atom(Atom::known("alpha")),
                parent: Some(TermNodeId(0)),
                first_child: None,
                last_child: None,
                next_sibling: Some(TermNodeId(4)),
            },
            TermNode {
                kind: TermNodeKind::Small(2),
                parent: Some(TermNodeId(0)),
                first_child: None,
                last_child: None,
                next_sibling: None,
            },
        ],
        root: TermNodeId(0),
        limbs: Vec::new(),
        bytes: Vec::new(),
        native_field_names: Vec::new(),
    }));
    Arc::new(NifCallTermDocument::Bounded {
        node: document.root(),
        document,
    })
}

#[test]
fn bounded_scalar_decode_preserves_the_exact_source() {
    let source = OwnedTerm::portable_small(42).expect("portable small");
    let (source, value) = drive::<i64>(OwnedDecodeSession::new(source));
    assert_eq!(value, 42);
    let (_source, second) = drive::<i64>(OwnedDecodeSession::new(source));
    assert_eq!(second, 42);
}

#[test]
fn bounded_document_session_seals_the_canonical_callback_carrier() {
    let source = OwnedTerm::portable_small(42).expect("portable small");
    let mut session = OwnedTermDocumentSession::new(source);
    let (source, document) = loop {
        match session.resume(1) {
            OwnedTermDocumentProgress::Pending {
                session: pending, ..
            } => session = pending,
            OwnedTermDocumentProgress::NeedCapacity {
                session: pending,
                request: OwnedTermDocumentCapacityRequest::CursorWork(required),
                ..
            } => {
                session = pending
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|failure| failure.session);
            }
            OwnedTermDocumentProgress::NeedCapacity {
                session: pending, ..
            } => session = pending,
            OwnedTermDocumentProgress::Ready {
                source, document, ..
            } => break (source, document),
            OwnedTermDocumentProgress::Failed { rejection, .. } => {
                panic!("callback document rejected: {rejection:?}")
            }
        }
    };
    assert!(matches!(
        document.kind(document.root()),
        Some(NodeKind::Small(42))
    ));
    let (_source, value) = drive::<i64>(OwnedDecodeSession::new(source));
    assert_eq!(value, 42);
}

#[test]
fn selected_hash_map_decode_preserves_children_under_small_work_slices() {
    let expected = std::collections::HashMap::from([
        ("alpha".to_owned(), vec![1_u64, 2, 3]),
        ("omega".to_owned(), vec![4_u64]),
    ]);
    let recipe = EncodeRecipe::try_from_owned(expected.clone())
        .unwrap_or_else(|_| panic!("prepare generic canonical map"));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (source, _fixture) = materialize(plan);
    let original_source = source.clone();
    type Map = std::collections::HashMap<String, Vec<u64>>;
    let mut session = OwnedDecodeSession::<Map>::new(source.clone());
    let mut yielded = false;
    loop {
        match session.resume(1) {
            OwnedDecodeProgress::Pending {
                session: pending,
                work_charged,
            } => {
                assert!(work_charged <= 1);
                yielded = true;
                session = pending;
            }
            OwnedDecodeProgress::NeedCapacity {
                session: pending,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = pending
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|_| panic!("small map cursor admission"));
            }
            OwnedDecodeProgress::Ready {
                source,
                value,
                work_charged,
                ..
            } => {
                assert!(work_charged <= 1);
                assert!(yielded);
                assert_eq!(value, expected);
                drop(source);
                break;
            }
            OwnedDecodeProgress::NeedCapacity { .. } => {
                panic!("small map storage admission")
            }
            OwnedDecodeProgress::Failed { rejection, .. } => {
                panic!("generic map rejected: {rejection:?}")
            }
        }
    }
    type Wrong = std::collections::HashMap<String, u64>;
    let mut session = OwnedDecodeSession::<Wrong>::new(source);
    loop {
        match session.resume(1) {
            OwnedDecodeProgress::Pending {
                session: pending,
                work_charged,
            } => {
                assert!(work_charged <= 1);
                session = pending;
            }
            OwnedDecodeProgress::NeedCapacity {
                session: pending,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = pending
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|_| panic!("wrong map cursor admission"));
            }
            OwnedDecodeProgress::Failed {
                source,
                rejection: OwnedDecodeRejection::Typed(error),
                work_charged,
                ..
            } => {
                assert!(work_charged <= 1);
                assert_eq!(error, ConvError::wrong_type("u64", "cons"));
                assert!(source.has_same_retained_root(&original_source));
                break;
            }
            OwnedDecodeProgress::NeedCapacity { .. } => panic!("wrong map output capacity"),
            _ => panic!("list cannot decode as an integer map value"),
        }
    }
}

#[test]
fn typed_skip_prunes_the_peeked_value_and_preserves_the_next_tuple_field() {
    let small = skip_first_tuple_value(vec![vec![1_i64, 2], vec![3]], |event| {
        matches!(event, DecodeEvent::BeginCons)
    });
    let large = skip_first_tuple_value(
        (0..2_048)
            .map(|value| vec![value, value + 1, value + 2])
            .collect::<Vec<_>>(),
        |event| matches!(event, DecodeEvent::BeginCons),
    );

    assert_eq!(large, small, "ignored list size must not add cursor work");
}

#[test]
fn typed_skip_prunes_binary_and_bignum_events_before_the_next_field() {
    let small_binary = skip_first_tuple_value(Bytes::from(vec![0xA5; 8]), |event| {
        matches!(event, DecodeEvent::BeginBinary { .. })
    });
    let large_binary = skip_first_tuple_value(Bytes::from(vec![0xA5; 65_536]), |event| {
        matches!(event, DecodeEvent::BeginBinary { .. })
    });
    let small_bigint = skip_first_tuple_value(BigInt::from(1_u8) << 128_usize, |event| {
        matches!(event, DecodeEvent::BeginBigInt { .. })
    });
    let large_bigint = skip_first_tuple_value(BigInt::from(1_u8) << 4_096_usize, |event| {
        matches!(event, DecodeEvent::BeginBigInt { .. })
    });

    assert_eq!(large_binary, small_binary);
    assert_eq!(large_bigint, small_bigint);
}

#[cfg(feature = "derive")]
#[test]
fn selected_derive_decodes_protocol_shapes() {
    assert_selected_decode::<SelectedDecodeEnvelope>();
    assert_selected_decode::<SelectedMapEnvelope>();
    assert_selected_decode::<SelectedProtocol>();
    let source = OwnedTerm::portable_atom(Atom::known("stop"));
    let (_source, value) = drive::<SelectedProtocol>(OwnedDecodeSession::new(source));
    assert_eq!(value, SelectedProtocol::Stop);
}

#[test]
fn malformed_decode_and_capacity_refusal_return_the_exact_source() {
    let source = OwnedTerm::portable_atom(Atom::known("not_an_integer"));
    let mut session = OwnedDecodeSession::<i64>::new(source);
    let source = loop {
        match session.resume(1) {
            OwnedDecodeProgress::Pending {
                session: pending, ..
            } => session = pending,
            OwnedDecodeProgress::NeedCapacity {
                session: pending,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = pending
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|failure| failure.session);
            }
            OwnedDecodeProgress::NeedCapacity {
                session: pending, ..
            } => session = pending,
            OwnedDecodeProgress::Failed { source, .. } => break source,
            OwnedDecodeProgress::Ready { .. } => {
                panic!("atom-to-integer decode must fail")
            }
        }
    };
    let (_source, atom) = drive::<Atom>(OwnedDecodeSession::new(source));
    assert_eq!(atom.as_str(), "not_an_integer");

    let source = OwnedTerm::portable_atom(Atom::known("capacity_source"));
    let failure = match OwnedDecodeSession::<Atom>::new(source).reserve_cursor_capacity(usize::MAX)
    {
        Ok(_) => panic!("impossible cursor capacity must be rejected"),
        Err(failure) => failure,
    };
    let (_source, atom) = drive::<Atom>(failure.session);
    assert_eq!(atom.as_str(), "capacity_source");
}

#[test]
fn deep_selected_lists_decode_in_bounded_slices() {
    const LENGTH: i64 = 2_048;
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let mut list = builder.nil()?;
        for value in (0..LENGTH).rev() {
            let head = builder.small(value)?;
            list = builder.cons(head, list)?;
        }
        builder.select_result(list)
    })
    .unwrap();
    let (source, _fixture) = materialize(plan);
    let (_source, values) = drive::<Vec<i64>>(OwnedDecodeSession::new(source));
    assert_eq!(values.len(), LENGTH as usize);
    assert_eq!(values.first(), Some(&0));
    assert_eq!(values.last(), Some(&(LENGTH - 1)));
}

#[cfg(feature = "derive")]
#[test]
fn selected_encode_recipe_keeps_owned_roles_outside_the_plan() {
    let payload = OwnedTerm::portable_atom(Atom::known("payload"));
    let recipe = EncodeRecipe::try_from_owned(SelectedEnvelope {
        sequence: 7,
        payload,
    })
    .unwrap_or_else(|_| panic!("selected recipe"));
    let (roles, _plan) = recipe.into_parts();
    assert_eq!(roles.len(), 1);
    let (_role, decoded) = drive::<Atom>(OwnedDecodeSession::new(
        roles.into_iter().next().expect("payload role"),
    ));
    assert_eq!(decoded.as_str(), "payload");
}

#[test]
fn composite_role_arity_saturates_before_exact_storage_admission() {
    let value = (ImpossibleRoles, ImpossibleRoles);
    assert_eq!(value.owned_role_count(), usize::MAX);
    let failure = match EncodeRecipe::try_from_owned(value) {
        Ok(_) => panic!("impossible exact role storage must reject"),
        Err(failure) => failure,
    };
    assert!(matches!(failure.rejection, EncodeRejection::Storage));
    assert!(failure.owned_roles.is_empty());
    let (_left, _right) = failure.source;
}

#[test]
fn selected_encode_context_delegates_bounded_canonical_maps() {
    let recipe = EncodeRecipe::try_from_owned(SelectedCanonicalMap)
        .unwrap_or_else(|failure| panic!("selected canonical map recipe: {:?}", failure.rejection));
    let (roles, _plan) = recipe.into_parts();
    assert!(roles.is_empty());
}

#[test]
fn selected_semantic_document_atom_is_canonical_and_source_free() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let left = SemanticTermDocument::from(Atom::known("registry_name"));
    let right = SemanticTermDocument::from(Atom::known("registry_name"));
    assert_eq!(left, right);
    let mut left_hash = DefaultHasher::new();
    left.hash(&mut left_hash);
    let mut right_hash = DefaultHasher::new();
    right.hash(&mut right_hash);
    assert_eq!(left_hash.finish(), right_hash.finish());
    let recipe = EncodeRecipe::try_from_owned(left)
        .unwrap_or_else(|failure| panic!("semantic atom recipe: {:?}", failure.rejection));
    assert!(recipe.into_parts().0.is_empty());
}

#[test]
fn selected_semantic_document_types_are_thread_safe_and_continuations_are_move_only() {
    fn assert_send<T: Send>() {}
    fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<SemanticTermDocument>();
    assert_send::<SemanticTermDocumentSource>();
    assert_send::<SemanticTermDocumentSession>();
    assert_send::<SemanticTermDocumentCapacityFailure>();
}

#[test]
fn selected_semantic_document_capacity_failure_recovers_the_exact_source() {
    let expected = Atom::known("capacity_source");
    let source = OwnedTerm::portable_atom(expected.clone());
    let failure = match SemanticTermDocumentSession::new(source).reserve_cursor_capacity(usize::MAX)
    {
        Ok(_) => panic!("impossible cursor allocation must reject"),
        Err(failure) => failure,
    };
    assert_eq!(
        failure.rejection,
        OwnedTermVisitCursorCapacityRejection::Storage
    );

    let source = failure.session.into_source().into_owned();
    let (source, decoded) = drive::<Atom>(OwnedDecodeSession::new(source));
    assert_eq!(decoded, expected);
    assert_eq!(source.as_portable_atom(), Some(&expected));
}

#[test]
fn selected_semantic_document_work_limit_recovers_the_exact_source() {
    let expected = Atom::known("work_limit_source");
    let source = OwnedTerm::portable_atom(expected.clone());
    let session = SemanticTermDocumentSession::from_session(
        dreamvm_bif_traits::TermDocumentSession::new(source),
        0,
    );
    let source = match session.resume() {
        SemanticTermDocumentProgress::Failed {
            source,
            rejection: SemanticTermDocumentRejection::WorkLimit,
            work_charged: 0,
        } => source,
        _ => panic!("zero total work must return the typed work-limit terminal"),
    };

    let source = source.into_owned();
    let (source, decoded) = drive::<Atom>(OwnedDecodeSession::new(source));
    assert_eq!(decoded, expected);
    assert_eq!(source.as_portable_atom(), Some(&expected));
}

#[test]
fn selected_semantic_document_unfinished_drop_and_explicit_retirement_are_contained() {
    let drop_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(SemanticTermDocumentSession::new(OwnedTerm::portable_atom(
            Atom::known("unfinished_source"),
        )));
    }));
    assert!(drop_result.is_ok());

    let retire_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        SemanticTermDocumentSource::from_owned(OwnedTerm::portable_atom(Atom::known(
            "explicitly_retired_source",
        )))
        .retire()
    }));
    assert_eq!(retire_result.expect("retirement remains contained"), Ok(()));
}

#[test]
fn selected_semantic_document_projection_is_multislice_and_exact() {
    const DEPTH: usize = 300;

    let identity_domain = VmIdentityDomain::new();
    let callback_document = local_fun_callback_document(&identity_domain, DEPTH);
    let recipe = EncodeRecipe::try_from_borrowed(&callback_document)
        .unwrap_or_else(|_| panic!("semantic source recipe must seal"));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (materialized, fixture) =
        materialize_in_domain(plan, identity_domain.clone(), Some(DEPTH * 3));
    let (source, semantic, slices, cursor_reservations) =
        project_semantic_document(SemanticTermDocumentSession::new(materialized));
    assert!(slices > 1);
    assert!(
        cursor_reservations > 0,
        "the same deep session must observe, reserve, and resume CursorWork"
    );
    assert_eq!(semantic.0, *callback_document);

    let roundtrip = EncodeRecipe::try_from_owned(semantic)
        .unwrap_or_else(|failure| panic!("semantic roundtrip: {:?}", failure.rejection));
    assert!(roundtrip.into_parts().0.is_empty());
    source.retire().expect("materialized source retires");
    drop(callback_document);
    drop(fixture);
}

#[test]
fn flat_call_list_materializes_iteratively_with_exact_tail() {
    const CELLS: usize = 8_192;
    let heads = (0..CELLS)
        .map(|index| Arc::new(NifCallTermDocument::Integer(index.into())))
        .collect();
    let document = Arc::new(NifCallTermDocument::flat_list(
        heads,
        Arc::new(NifCallTermDocument::Nil),
    ));
    let recipe = EncodeRecipe::try_from_owned(Arc::clone(&document))
        .unwrap_or_else(|failure| panic!("flat list recipe: {:?}", failure.rejection));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (source, fixture) = materialize_in_domain(plan, VmIdentityDomain::new(), Some(CELLS * 4));
    let (_source, built) = project_document(OwnedTermDocumentSession::new(source));
    let mut cursor = built.root();
    for index in 0..CELLS {
        assert!(matches!(built.kind(cursor), Some(TermNodeKind::Cons)));
        let head = built.child_at(cursor, 0).expect("head");
        assert!(matches!(
            built.kind(head),
            Some(TermNodeKind::Small(value)) if *value == index as i64
        ));
        cursor = built.child_at(cursor, 1).expect("tail");
    }
    assert!(matches!(built.kind(cursor), Some(TermNodeKind::Nil)));
    drop(document);
    drop(fixture);
}

#[test]
fn callback_materialization_canonicalizes_unordered_map_keys() {
    let recipe = EncodeRecipe::try_from_owned(unordered_callback_map())
        .unwrap_or_else(|failure| panic!("callback map recipe: {:?}", failure.rejection));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (source, _fixture) = materialize(plan);
    let (_source, document) = project_document(OwnedTermDocumentSession::new(source));
    let root = document.root();
    assert_eq!(document.map_pair_count(root), Some(2));
    // Resident flat maps use the receiving registry's atom ranks. The
    // portable callback document's lexical key order is not that layout.
    let mut expected = [
        (atom_registry::intern_atom(&Atom::known("alpha")), 2),
        (atom_registry::intern_atom(&Atom::known("zeta")), 1),
    ];
    expected.sort_unstable_by_key(|(key, _)| key.index());
    for (ordinal, (key, value)) in expected.iter().enumerate() {
        assert_eq!(
            document.atom_name(document.child_at(root, ordinal * 2).expect("map key")),
            Some(key.atom().as_str()),
        );
        assert!(matches!(
            document.kind(document.child_at(root, ordinal * 2 + 1).expect("map value")),
            Some(TermNodeKind::Small(actual)) if actual == value,
        ));
    }
}

#[test]
fn constructed_callback_cons_and_map_materialize_through_selected_builder() {
    let source = Arc::new(NifCallTermDocument::map(vec![(
        Arc::new(NifCallTermDocument::Atom(Atom::known("payload"))),
        Arc::new(NifCallTermDocument::cons(
            Arc::new(NifCallTermDocument::Integer(7_u8.into())),
            Arc::new(NifCallTermDocument::Nil),
        )),
    )]));
    let recipe = EncodeRecipe::try_from_owned(source)
        .unwrap_or_else(|failure| panic!("constructed callback recipe: {:?}", failure.rejection));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (source, _fixture) = materialize(plan);
    let (_source, document) = project_document(OwnedTermDocumentSession::new(source));
    let root = document.root();
    assert_eq!(document.map_pair_count(root), Some(1));
    assert_eq!(
        document.atom_name(document.child_at(root, 0).expect("map key")),
        Some("payload")
    );
    let list = document.child_at(root, 1).expect("map value");
    assert!(matches!(document.kind(list), Some(TermNodeKind::Cons)));
    assert!(matches!(
        document.kind(document.child_at(list, 0).expect("list head")),
        Some(TermNodeKind::Small(7))
    ));
    assert!(matches!(
        document.kind(document.child_at(list, 1).expect("list tail")),
        Some(TermNodeKind::Nil)
    ));
}

#[test]
fn constructed_callback_magic_reference_retains_payload_at_destination() {
    let identity_domain = VmIdentityDomain::new();
    let identity = identity_domain
        .mint_ref([31, 0, 0])
        .expect("one resource reference identity");
    let program = Arc::new(41_u8);
    let observer = Arc::downgrade(&program);
    let source = Arc::new(NifCallTermDocument::MagicReference {
        identity: identity.clone(),
        payload: MagicPayload::new(program),
    });
    let recipe = EncodeRecipe::try_from_owned(source)
        .unwrap_or_else(|failure| panic!("magic callback recipe: {:?}", failure.rejection));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (owned, fixture) = materialize_in_domain(plan, identity_domain, None);
    assert!(observer.upgrade().is_some());
    let (owned, projected) = project_document(OwnedTermDocumentSession::new(owned));
    assert_eq!(
        projected.kind(projected.root()),
        Some(&NodeKind::Reference(identity))
    );
    drop(owned);
    drop(fixture);
    assert!(observer.upgrade().is_none());
}

#[test]
fn callback_materialization_preserves_a_local_fun_and_its_environment() {
    let identity_domain = VmIdentityDomain::new();
    let expected_creator = identity_domain
        .mint_pid(0, 0)
        .expect("the callback VM has an init pid");
    let source = local_fun_callback_document(&identity_domain, 0);
    let recipe = EncodeRecipe::try_from_borrowed(&source)
        .unwrap_or_else(|_| panic!("local fun callback recipe must seal"));
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (materialized, fixture) = materialize_in_domain(plan, identity_domain, Some(16));
    let (materialized_source, projected) =
        project_document(OwnedTermDocumentSession::new(materialized));
    assert_projected_local_fun(&projected, projected.root(), &expected_creator);
    drop(source);
    drop(projected);
    drop(materialized_source);
    drop(fixture);
}

#[test]
fn callback_materialization_handles_deep_documents_on_a_small_stack() {
    std::thread::Builder::new()
        .name("deep-selected-callback-materialization".into())
        .stack_size(128 * 1024)
        .spawn(|| {
            const DEPTH: usize = 1_000;
            let identity_domain = VmIdentityDomain::new();
            let expected_creator = identity_domain
                .mint_pid(0, 0)
                .expect("the callback VM has an init pid");
            let source = local_fun_callback_document(&identity_domain, DEPTH);
            let recipe = EncodeRecipe::try_from_borrowed(&source)
                .unwrap_or_else(|_| panic!("deep callback recipe must seal"));
            let (roles, plan) = recipe.into_parts();
            assert!(roles.is_empty());
            let runtime = VmIdentityRuntimeOwner::new(identity_domain);
            let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
            let mut heap =
                ProcessHeap::with_capacity_in_term_domain(&lease, DEPTH.saturating_mul(3))
                    .expect("deep callback destination heap");
            let commit = heap
                .with_term_scope(|mut scope| {
                    scope
                        .prepare_term_build(
                            &lease,
                            plan,
                            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                                .unwrap(),
                            |atom: Atom| {
                                Ok::<AtomIndex, Infallible>(atom_registry::intern_atom(&atom))
                            },
                            |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                        )
                        .unwrap()
                        .build()
                })
                .expect("deep callback materialization must complete");
            let mut result = heap.with_term_scope(|scope| scope.nil());
            commit.into_parts().0.publish_into(&mut result);
            let mut detach_retirement = None;
            let detached = heap.with_term_scope(|mut scope| {
                scope.detach_owned_term(&lease, result, &mut detach_retirement)
            });
            drop(heap);
            if let Some(cancellation) = detach_retirement {
                cancellation
                    .retire()
                    .expect("deep callback detach cancellation retires");
            }
            let materialized = detached.result.expect("deep callback result must detach");
            let (materialized_source, projected) =
                project_document(OwnedTermDocumentSession::new(materialized));
            let mut node = projected.root();
            for _ in 0..DEPTH {
                node = projected.child_at(node, 0).expect("one tuple child");
            }
            assert_projected_local_fun(&projected, node, &expected_creator);
            drop(source);
            drop(projected);
            drop(materialized_source);
            drop(lease);
            drop(owner);
            drop(runtime);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn rustler_call_maps_with_ordinary_keys_are_not_refused_by_a_fixed_work_budget() {
    let binary_keys = (0..15_u8)
        .map(|index| NifCallTermDocument::Binary(Arc::from(vec![b'a' + index; 30])))
        .collect::<Vec<_>>();
    let integer_keys = (0..129_i64)
        .map(|index| NifCallTermDocument::Integer(index.into()))
        .collect::<Vec<_>>();
    for keys in [binary_keys, integer_keys] {
        let pairs = keys
            .into_iter()
            .map(|key| (Arc::new(key), Arc::new(NifCallTermDocument::Nil)))
            .collect();
        let document = Arc::new(NifCallTermDocument::Map(pairs));
        let recipe = EncodeRecipe::try_from_borrowed(&document);
        assert!(
            recipe.is_ok(),
            "an ordinary map is within the call-document map budget"
        );
    }
}

#[test]
fn selected_native_map_encoder_preserves_large_nested_maps() {
    let expected = (0_u64..40)
        .map(|key| {
            (
                key,
                (0_u64..33)
                    .map(|child| (child, key + child))
                    .collect::<std::collections::HashMap<_, _>>(),
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    let recipe = EncodeRecipe::try_from_borrowed(&expected).unwrap_or_else(|failure| {
        panic!("large canonical map recipe: {:?}", failure.into_parts().1)
    });
    let (roles, plan) = recipe.into_parts();
    assert!(roles.is_empty());
    let (source, _fixture) = materialize(plan);
    let (_, actual) = drive::<std::collections::HashMap<u64, std::collections::HashMap<u64, u64>>>(
        OwnedDecodeSession::new(source),
    );
    assert_eq!(actual, expected);
}

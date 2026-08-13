//! Identity provenance through DREAM's real ETF and distribution codecs.
//!
//! ADR 0040 distinguishes source-erased ETF input from a term whose source VM
//! is still known. These regressions compose that policy with both distribution
//! wire forms instead of testing a DREAM-only conversion:
//!
//! - cache-disabled `'p'` pass-through;
//! - warmed `DFLAG_DIST_HDR_ATOM_CACHE` `'D'` frames;
//! - the direct DREAM ETF codec, plain and `COMPRESSED_EXT`; and
//! - known-source cross-VM transfer before distribution encoding.
//!
//! OTP 29's `external.c` is the authority for the boundary. `enc_internal_pid`
//! and the corresponding port/reference arms project an internal value's
//! current node incarnation. `dec_is_this_node`, `dec_pid`, and the
//! port/reference decode arms internalize only an exact current node and
//! creation, with the internal numeric bounds applied afterward. Atom-cache
//! references are resolved by `dec_atom` before those identity decisions, so
//! cache selection cannot change provenance.

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::{
    EtfError, binary_to_term, binary_to_term_in_domain, dream_to_etf, etf_to_dream,
    etf_to_dream_in_domain, term_to_binary,
};
use dreamvm_term::{
    AtomIndex, FunClosure, FunKind, IdentityClassificationError, NativeRecord,
    NodeIdentityReservation, OffHeapTerm, Pid, Port, Ref, ReprView, Term, VmIdentityDomain,
    VmIdentityIncarnationToken, VmIdentityRuntimeOwner, transfer_off_heap_term_to_vm,
};
use erly_erldist::{Connection, DFlag, DFlags, DistEvent, DistMessage};
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Port as ErlPort, Ref as ErlRef};
use flate2::{Compression, write::ZlibEncoder};
use std::io::Write;

const CURRENT_NODE: &str = "receiver@identity-transport.test";
const CURRENT_CREATION: u32 = 41;
const STALE_CREATION: u32 = 40;
const FOREIGN_NODE: &str = "foreign@identity-transport.test";
const FOREIGN_CREATION: u32 = 17;
const DEEP_NESTING: usize = 10_000;

#[derive(Clone, Copy)]
enum WireMode {
    PassThrough,
    AtomCache,
}

impl WireMode {
    fn flags(self) -> DFlags {
        match self {
            Self::PassThrough => DFlags::default().clear(DFlag::DistHdrAtomCache),
            Self::AtomCache => DFlags::default(),
        }
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid test atom")
}

fn atom_index(name: &str) -> AtomIndex {
    AtomIndex::pack(atom(name), 0, 0)
}

fn activate(domain: &VmIdentityDomain, node: &str, creation: u32) -> VmIdentityIncarnationToken {
    let token = domain
        .begin_distribution_incarnation()
        .expect("begin distribution incarnation");
    let mut reservation =
        NodeIdentityReservation::exact(NodeName::parse(node).expect("valid node"), creation)
            .expect("reserve exact test identity");
    domain
        .activate_distribution(&token, &mut reservation)
        .expect("activate test identity");
    token
}

fn external_pid(node: &str, id: u32, creation: u32) -> Term {
    Term::pid(Pid::external(ErlPid::new(atom(node), id, 0, creation)))
}

fn external_port(node: &str, id: u64, creation: u32) -> Term {
    Term::port(Port::external(ErlPort::new(atom(node), id, creation)))
}

fn external_ref(node: &str, id: u32, creation: u32) -> Term {
    Term::reference(Ref::external(
        ErlRef::new(atom(node), creation, &[id, 0, 0]).expect("valid test reference"),
    ))
}

fn identity_matrix() -> Term {
    let improper = Term::cons(
        external_pid(CURRENT_NODE, 101, CURRENT_CREATION),
        Term::cons(
            external_port(CURRENT_NODE, 201, CURRENT_CREATION),
            external_ref(FOREIGN_NODE, 301, FOREIGN_CREATION),
        ),
    );
    let map = Term::map_from_pairs(vec![
        (
            external_pid(CURRENT_NODE, 102, CURRENT_CREATION),
            external_port(CURRENT_NODE, 202, STALE_CREATION),
        ),
        (
            external_port(FOREIGN_NODE, 203, FOREIGN_CREATION),
            external_ref(CURRENT_NODE, 302, CURRENT_CREATION),
        ),
        (
            external_ref(CURRENT_NODE, 303, STALE_CREATION),
            external_pid(FOREIGN_NODE, 103, FOREIGN_CREATION),
        ),
    ]);
    let closure = Term::fun(FunClosure {
        module: atom_index("identity_transport"),
        function: atom_index("closure"),
        arity: 0,
        fun_label: 0,
        env: vec![
            external_port(CURRENT_NODE, 204, STALE_CREATION),
            external_ref(FOREIGN_NODE, 304, FOREIGN_CREATION),
        ],
        index: 1,
        old_index: 1,
        old_uniq: 2,
        new_uniq: Some(Box::new([3; 16])),
        kind: FunKind::Local,
        creator: Some(Pid::external(ErlPid::new(
            atom(CURRENT_NODE),
            104,
            0,
            CURRENT_CREATION,
        ))),
    });
    let record = Term::native_record(NativeRecord {
        module: atom_index("identity_transport"),
        name: atom_index("identity_record"),
        is_exported: true,
        fields: vec![
            (
                atom_index("pid"),
                external_pid(CURRENT_NODE, 105, STALE_CREATION),
            ),
            (
                atom_index("port"),
                external_port(FOREIGN_NODE, 205, FOREIGN_CREATION),
            ),
            (
                atom_index("reference"),
                external_ref(CURRENT_NODE, 305, CURRENT_CREATION),
            ),
        ],
    });
    let mut deep = Term::tuple(vec![
        external_pid(CURRENT_NODE, 106, CURRENT_CREATION),
        external_port(CURRENT_NODE, 206, STALE_CREATION),
        external_ref(FOREIGN_NODE, 306, FOREIGN_CREATION),
    ]);
    for _ in 0..DEEP_NESTING {
        deep = Term::tuple1(deep);
    }

    Term::tuple(vec![
        external_pid(CURRENT_NODE, 100, CURRENT_CREATION),
        external_port(CURRENT_NODE, 200, STALE_CREATION),
        external_ref(FOREIGN_NODE, 300, FOREIGN_CREATION),
        improper,
        map,
        closure,
        record,
        deep,
    ])
}

fn compressed_external(term: &Term) -> Vec<u8> {
    let plain = term_to_binary(term).expect("encode plain ETF");
    let body = &plain[1..];
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(body).expect("compress ETF body");
    let compressed = encoder.finish().expect("finish ETF compression");
    let size = u32::try_from(body.len()).expect("test payload fits COMPRESSED_EXT");
    let mut result = Vec::with_capacity(6 + compressed.len());
    result.extend_from_slice(&[131, 80]);
    result.extend_from_slice(&size.to_be_bytes());
    result.extend_from_slice(&compressed);
    result
}

#[derive(Debug, Default, PartialEq, Eq)]
struct IdentityCounts {
    current_pid: usize,
    stale_pid: usize,
    foreign_pid: usize,
    current_port: usize,
    stale_port: usize,
    foreign_port: usize,
    current_ref: usize,
    stale_ref: usize,
    foreign_ref: usize,
}

fn classify_node(node: &Atom, creation: u32) -> &'static str {
    if node.as_str() == CURRENT_NODE && creation == CURRENT_CREATION {
        "current"
    } else if node.as_str() == CURRENT_NODE && creation == STALE_CREATION {
        "stale"
    } else if node.as_str() == FOREIGN_NODE && creation == FOREIGN_CREATION {
        "foreign"
    } else {
        panic!("unexpected identity incarnation {node}/{creation}");
    }
}

fn inspect_identity_matrix(
    term: &Term,
    domain: &VmIdentityDomain,
    current_should_be_local: bool,
) -> IdentityCounts {
    let mut counts = IdentityCounts::default();
    let mut work = vec![term];
    while let Some(term) = work.pop() {
        match term.view() {
            ReprView::Pid(pid) => {
                let canonical = pid.to_erly();
                match classify_node(canonical.node(), canonical.creation()) {
                    "current" => {
                        assert_eq!(pid.local_parts(domain).is_some(), current_should_be_local);
                        counts.current_pid += 1;
                    }
                    "stale" => {
                        assert!(pid.local_parts(domain).is_none());
                        counts.stale_pid += 1;
                    }
                    "foreign" => {
                        assert!(pid.local_parts(domain).is_none());
                        counts.foreign_pid += 1;
                    }
                    _ => unreachable!(),
                }
            }
            ReprView::Port(port) => {
                let canonical = port.to_erly();
                match classify_node(canonical.node(), canonical.creation()) {
                    "current" => {
                        assert_eq!(port.local_parts(domain).is_some(), current_should_be_local);
                        counts.current_port += 1;
                    }
                    "stale" => {
                        assert!(port.local_parts(domain).is_none());
                        counts.stale_port += 1;
                    }
                    "foreign" => {
                        assert!(port.local_parts(domain).is_none());
                        counts.foreign_port += 1;
                    }
                    _ => unreachable!(),
                }
            }
            ReprView::Ref(reference) => {
                let canonical = reference.to_erly();
                match classify_node(canonical.node(), canonical.creation()) {
                    "current" => {
                        assert_eq!(
                            reference.local_parts(domain).is_some(),
                            current_should_be_local
                        );
                        counts.current_ref += 1;
                    }
                    "stale" => {
                        assert!(reference.local_parts(domain).is_none());
                        counts.stale_ref += 1;
                    }
                    "foreign" => {
                        assert!(reference.local_parts(domain).is_none());
                        counts.foreign_ref += 1;
                    }
                    _ => unreachable!(),
                }
            }
            ReprView::Tuple(elements) => work.extend(elements.iter()),
            ReprView::Cons(head, tail) => {
                work.push(head);
                work.push(tail);
            }
            ReprView::Map(pairs) => {
                for (key, value) in pairs {
                    work.push(key);
                    work.push(value);
                }
            }
            ReprView::HamtMap(map) => {
                for (key, value) in map.iter() {
                    work.push(key);
                    work.push(value);
                }
            }
            ReprView::Fun(fun) => {
                if let Some(creator) = &fun.creator {
                    let canonical = creator.to_erly();
                    match classify_node(canonical.node(), canonical.creation()) {
                        "current" => {
                            assert_eq!(
                                creator.local_parts(domain).is_some(),
                                current_should_be_local
                            );
                            counts.current_pid += 1;
                        }
                        "stale" => {
                            assert!(creator.local_parts(domain).is_none());
                            counts.stale_pid += 1;
                        }
                        "foreign" => {
                            assert!(creator.local_parts(domain).is_none());
                            counts.foreign_pid += 1;
                        }
                        _ => unreachable!(),
                    }
                }
                work.extend(fun.env.iter());
            }
            ReprView::NativeRecord(record) => {
                work.extend(record.fields.iter().map(|(_, value)| value));
            }
            _ => {}
        }
    }
    counts
}

fn assert_deep_leaf(term: &Term) {
    let ReprView::Tuple(root) = term.view() else {
        panic!("matrix root");
    };
    let mut cursor = &root[7];
    for _ in 0..DEEP_NESTING {
        let ReprView::Tuple(one) = cursor.view() else {
            panic!("deep unary tuple");
        };
        assert_eq!(one.len(), 1);
        cursor = &one[0];
    }
    assert!(matches!(cursor.view(), ReprView::Tuple(leaf) if leaf.len() == 3));
}

#[test]
fn direct_and_distribution_cache_modes_preserve_the_full_identity_matrix() {
    let domain = VmIdentityDomain::new();
    let _runtime_owner = VmIdentityRuntimeOwner::new(domain.clone());
    let _token = activate(&domain, CURRENT_NODE, CURRENT_CREATION);
    let source = identity_matrix();
    let expected = IdentityCounts {
        current_pid: 5,
        stale_pid: 1,
        foreign_pid: 1,
        current_port: 1,
        stale_port: 4,
        foreign_port: 2,
        current_ref: 2,
        stale_ref: 1,
        foreign_ref: 4,
    };

    let plain = term_to_binary(&source).expect("direct ETF encode");
    let direct =
        binary_to_term_in_domain(&plain, &domain, None).expect("direct VM-bound ETF decode");
    assert_eq!(inspect_identity_matrix(&direct, &domain, true), expected);
    assert_deep_leaf(&direct);

    let compressed = compressed_external(&source);
    let compressed_direct = binary_to_term_in_domain(&compressed, &domain, None)
        .expect("compressed direct VM-bound ETF decode");
    assert_eq!(
        inspect_identity_matrix(&compressed_direct, &domain, true),
        expected
    );
    assert_deep_leaf(&compressed_direct);

    let generic = dream_to_etf(&source).expect("generic ETF projection");
    let generic_bound = etf_to_dream_in_domain(&generic, &AtomTable::default(), &domain, None)
        .expect("generic VM-bound decode");
    assert_eq!(
        inspect_identity_matrix(&generic_bound, &domain, true),
        expected
    );

    for mode in [WireMode::PassThrough, WireMode::AtomCache] {
        let flags = mode.flags();
        let mut sender = Connection::establish(flags, 1, 1);
        let mut receiver = Connection::establish(flags, 1, 1);
        let target = ErlPid::new(atom("peer@identity-transport.test"), 1, 0, 7);
        let mut second_payload = None;
        for round in 0..2 {
            let frame = sender
                .send(DistMessage::Send {
                    to: target.clone(),
                    message: generic.clone(),
                    trace_token: None,
                })
                .expect("encode distribution payload");
            match mode {
                WireMode::PassThrough => {
                    assert_eq!(frame[4], b'p');
                    assert!(sender.atom_cache_stats().is_none());
                }
                WireMode::AtomCache => {
                    assert_eq!(&frame[4..6], &[131, b'D']);
                    let stats = sender.atom_cache_stats().expect("active atom cache");
                    if round == 1 {
                        assert!(stats.outbound_hits > 0);
                    }
                }
            }
            let mut messages = receiver
                .feed_bytes(&frame)
                .into_iter()
                .filter_map(|event| match event {
                    DistEvent::Message(message) => Some(*message),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(messages.len(), 1);
            let DistMessage::Send { message, .. } = messages.remove(0) else {
                panic!("expected DOP_SEND");
            };
            second_payload = Some(message);
        }
        let received = etf_to_dream_in_domain(
            &second_payload.expect("second distribution payload"),
            &AtomTable::default(),
            &domain,
            None,
        )
        .expect("classify distribution payload");
        assert_eq!(inspect_identity_matrix(&received, &domain, true), expected);
        assert_deep_leaf(&received);
    }

    // Raw entry points have no VM authority: the same bytes/tree remain
    // External even when their visible node and creation are exact-current.
    let raw_direct = binary_to_term(&plain).expect("raw direct decode");
    let raw_generic = etf_to_dream(&generic, &AtomTable::default()).expect("raw generic decode");
    for raw in [&raw_direct, &raw_generic] {
        let counts = inspect_identity_matrix(raw, &domain, false);
        assert_eq!(counts, expected);
    }
}

#[test]
fn known_source_transfer_stays_external_through_both_distribution_wire_modes() {
    let source = VmIdentityDomain::new();
    let source_owner = VmIdentityRuntimeOwner::new(source.clone());
    let _source_token = activate(&source, "source@identity-transport.test", 73);
    let destination = VmIdentityDomain::new();
    let _destination_owner = VmIdentityRuntimeOwner::new(destination.clone());
    let _destination_token = activate(&destination, "destination@identity-transport.test", 91);

    let internal = Term::tuple(vec![
        Term::pid(source.mint_pid(7, 2).expect("source pid")),
        Term::port(source.mint_port(11).expect("source port")),
        Term::reference(source.mint_ref([13, 0, 0]).expect("source ref")),
    ]);
    drop(source_owner);
    let transferred = transfer_off_heap_term_to_vm(OffHeapTerm::detach(&internal), &destination)
        .expect("terminal distributed source remains portable")
        .into_term();

    let ReprView::Tuple(transferred_fields) = transferred.view() else {
        panic!("transferred tuple");
    };
    assert!(transferred_fields.iter().all(|term| match term.view() {
        ReprView::Pid(pid) => pid.local_parts(&destination).is_none(),
        ReprView::Port(port) => port.local_parts(&destination).is_none(),
        ReprView::Ref(reference) => reference.local_parts(&destination).is_none(),
        _ => false,
    }));

    for mode in [WireMode::PassThrough, WireMode::AtomCache] {
        let flags = mode.flags();
        let mut sender = Connection::establish(flags, 1, 1);
        let mut receiver = Connection::establish(flags, 1, 1);
        let frame = sender
            .send(DistMessage::Send {
                to: ErlPid::new(atom("peer@identity-transport.test"), 2, 0, 7),
                message: dream_to_etf(&transferred).expect("generic transfer projection"),
                trace_token: None,
            })
            .expect("encode transferred payload");
        let events = receiver.feed_bytes(&frame);
        let [DistEvent::Message(message)] = events.as_slice() else {
            panic!("one distribution message expected");
        };
        let DistMessage::Send { message, .. } = message.as_ref() else {
            panic!("DOP_SEND expected");
        };
        let received = etf_to_dream_in_domain(message, &AtomTable::default(), &destination, None)
            .expect("decode transferred payload");
        let ReprView::Tuple(fields) = received.view() else {
            panic!("received tuple");
        };
        assert!(matches!(fields[0].view(), ReprView::Pid(pid)
            if pid.local_parts(&destination).is_none()
                && pid.to_erly().node().as_str() == "source@identity-transport.test"));
        assert!(matches!(fields[1].view(), ReprView::Port(port)
            if port.local_parts(&destination).is_none()
                && port.to_erly().node().as_str() == "source@identity-transport.test"));
        assert!(matches!(fields[2].view(), ReprView::Ref(reference)
            if reference.local_parts(&destination).is_none()
                && reference.to_erly().node().as_str() == "source@identity-transport.test"));
    }

    assert!(
        NodeIdentityReservation::exact(
            NodeName::parse("source@identity-transport.test").unwrap(),
            73,
        )
        .is_err(),
        "a terminal source lease prevents another VM from aliasing its pair"
    );
}

#[test]
fn stale_restart_and_terminal_classification_are_wire_mode_independent() {
    let domain = VmIdentityDomain::new();
    let owner = VmIdentityRuntimeOwner::new(domain.clone());
    let first_token = activate(&domain, "restart@identity-transport.test", 101);
    let retained = Term::tuple(vec![
        Term::pid(domain.mint_pid(21, 0).unwrap()),
        Term::port(domain.mint_port(22).unwrap()),
        Term::reference(domain.mint_ref([23, 0, 0]).unwrap()),
    ]);
    let old_generic = dream_to_etf(&retained).expect("old incarnation projection");
    let old_direct = term_to_binary(&retained).expect("old direct ETF");

    domain
        .finish_distribution_stop(first_token)
        .expect("finish first incarnation");
    let stale = binary_to_term_in_domain(&old_direct, &domain, None)
        .expect("old incarnation becomes external after stop");
    let ReprView::Tuple(stale_fields) = stale.view() else {
        panic!("stale tuple");
    };
    assert!(stale_fields.iter().all(|term| match term.view() {
        ReprView::Pid(pid) => pid.local_parts(&domain).is_none(),
        ReprView::Port(port) => port.local_parts(&domain).is_none(),
        ReprView::Ref(reference) => reference.local_parts(&domain).is_none(),
        _ => false,
    }));

    let second_token = domain.begin_distribution_incarnation().unwrap();
    let mut second = NodeIdentityReservation::select(
        NodeName::parse("restart@identity-transport.test").unwrap(),
        101,
    );
    let second_creation = second.wire_identity().creation();
    assert_ne!(
        second_creation, 101,
        "the retained stale External values keep the old creation leased"
    );
    domain
        .activate_distribution(&second_token, &mut second)
        .unwrap();
    let current = Term::tuple(vec![
        Term::pid(domain.mint_pid(21, 0).unwrap()),
        Term::port(domain.mint_port(22).unwrap()),
        Term::reference(domain.mint_ref([23, 0, 0]).unwrap()),
    ]);
    let current_generic = dream_to_etf(&current).unwrap();

    for mode in [WireMode::PassThrough, WireMode::AtomCache] {
        let flags = mode.flags();
        let mut sender = Connection::establish(flags, 1, 1);
        let mut receiver = Connection::establish(flags, 1, 1);
        for (payload, should_be_local) in [
            (old_generic.clone(), false),
            (current_generic.clone(), true),
        ] {
            let frame = sender
                .send(DistMessage::Send {
                    to: ErlPid::new(atom("peer@identity-transport.test"), 3, 0, 7),
                    message: payload,
                    trace_token: None,
                })
                .unwrap();
            let events = receiver.feed_bytes(&frame);
            let [DistEvent::Message(message)] = events.as_slice() else {
                panic!("one distribution message expected");
            };
            let DistMessage::Send { message, .. } = message.as_ref() else {
                panic!("DOP_SEND expected");
            };
            let decoded =
                etf_to_dream_in_domain(message, &AtomTable::default(), &domain, None).unwrap();
            let ReprView::Tuple(fields) = decoded.view() else {
                panic!("identity tuple");
            };
            for field in fields {
                let local = match field.view() {
                    ReprView::Pid(pid) => pid.local_parts(&domain).is_some(),
                    ReprView::Port(port) => port.local_parts(&domain).is_some(),
                    ReprView::Ref(reference) => reference.local_parts(&domain).is_some(),
                    _ => panic!("identity field"),
                };
                assert_eq!(local, should_be_local);
            }
        }
    }

    let current_direct = term_to_binary(&current).unwrap();
    drop(owner);
    assert!(matches!(
        binary_to_term_in_domain(&current_direct, &domain, None),
        Err(EtfError::IdentityClassification(
            IdentityClassificationError::Terminal
        ))
    ));
    assert!(matches!(
        etf_to_dream_in_domain(&current_generic, &AtomTable::default(), &domain, None),
        Err(EtfError::IdentityClassification(
            IdentityClassificationError::Terminal
        ))
    ));
}

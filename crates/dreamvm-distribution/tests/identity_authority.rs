//! Distribution identity-authority and opcode-role regressions.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_distribution::apply_events_to_table;
use dreamvm_distribution::{DistError, collect_dist_events};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{PendingDistRelationshipNoproc, ProcessTable};
use dreamvm_resources::{DistEvent, DistInbox};
use dreamvm_term::VmIdentityDomain;
use erly_erldist::{AltactTarget, SpawnOption, SpawnReplyFlags, SpawnResult};
use erly_erldist_tokio::{DistMessage, MonitorTarget};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName, Pid, Ref};

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid test atom")
}

fn pid(node: &str, id: u32, creation: u32) -> Pid {
    Pid::new(atom(node), id, 0, creation)
}

fn reference(node: &str, id: u32, creation: u32) -> Ref {
    Ref::new(atom(node), creation, &[id]).expect("valid test reference")
}

#[test]
fn connection_bound_source_cannot_claim_another_peer() {
    let domain = VmIdentityDomain::new();
    let (tx, rx) = DistInbox::new_in_domain(domain.clone());
    let peer = NodeName::parse("peer@host").expect("valid peer node");
    let local = domain.mint_pid(7, 0).expect("valid local pid").to_erly();
    let message = DistMessage::Link {
        from: pid("spoofed@host", 1, 3),
        to: local,
    };

    let error = collect_dist_events(&message, &Arc::new(AtomTable::default()), &tx, &peer)
        .expect_err("a LINK source must belong to the carrying peer");

    assert!(matches!(
        error,
        DistError::PeerSourceMismatch { opcode: "LINK", .. }
    ));
    assert!(rx.drain().is_empty());
}

#[test]
fn name_monitor_event_retains_the_carrying_peer() {
    let domain = VmIdentityDomain::new();
    let (tx, rx) = DistInbox::new_in_domain(domain);
    let peer = NodeName::parse("peer@host").expect("valid peer node");
    let message = DistMessage::MonitorP {
        from: pid("peer@host", 11, 3),
        to: MonitorTarget::Name(atom("worker")),
        ref_: reference("peer@host", 13, 3),
    };

    assert!(
        collect_dist_events(&message, &Arc::new(AtomTable::default()), &tx, &peer,)
            .expect("valid name monitor")
    );
    assert!(matches!(
        rx.drain().as_slice(),
        [DistEvent::MonitorPName { peer_node, .. }] if peer_node == &peer
    ));
}

#[test]
fn spawn_semantic_pids_may_name_third_or_local_nodes_and_peer_is_retained() {
    let domain = VmIdentityDomain::new();
    let (tx, rx) = DistInbox::new_in_domain(domain.clone());
    let peer = NodeName::parse("peer@host").expect("valid peer node");
    let request_id = reference("third@host", 17, 4);
    let from = pid("third@host", 19, 4);
    let group_leader = domain
        .mint_pid(23, 0)
        .expect("valid local group leader")
        .to_erly();
    let message = DistMessage::SpawnRequest {
        request_id: request_id.clone(),
        from: from.clone(),
        group_leader,
        module: atom("erlang"),
        function: atom("apply"),
        arity: 0,
        arg_list: EtfTerm::Nil,
        options: vec![SpawnOption::Monitor].into(),
        trace_token: None,
    };

    assert!(
        collect_dist_events(&message, &Arc::new(AtomTable::default()), &tx, &peer,)
            .expect("third-node semantic identities are valid")
    );
    let events = rx.drain();
    let [
        DistEvent::SpawnRequest {
            peer_node,
            request_id: retained_ref,
            from: retained_from,
            group_leader: retained_group_leader,
            ..
        },
    ] = events.as_slice()
    else {
        panic!("expected one spawn-request event");
    };
    assert_eq!(peer_node, &peer);
    assert_eq!(retained_ref.to_erly(), request_id);
    assert_eq!(retained_from.to_erly(), from);
    assert!(retained_group_leader.local_parts(&domain).is_some());
}

#[test]
fn otp_external_only_roles_reject_exact_current_identities() {
    let domain = VmIdentityDomain::new();
    let peer = NodeName::parse("peer@host").expect("valid peer node");
    let local_pid = domain.mint_pid(31, 0).expect("valid local pid").to_erly();
    let local_ref = domain
        .mint_ref([37, 0, 0])
        .expect("valid local reference")
        .to_erly();
    let atoms = Arc::new(AtomTable::default());

    let cases = [
        DistMessage::SpawnRequest {
            request_id: local_ref.clone(),
            from: pid("third@host", 1, 2),
            group_leader: local_pid.clone(),
            module: atom("erlang"),
            function: atom("apply"),
            arity: 0,
            arg_list: EtfTerm::Nil,
            options: Vec::new().into(),
            trace_token: None,
        },
        DistMessage::SpawnRequest {
            request_id: reference("third@host", 2, 2),
            from: local_pid.clone(),
            group_leader: local_pid.clone(),
            module: atom("erlang"),
            function: atom("apply"),
            arity: 0,
            arg_list: EtfTerm::Nil,
            options: Vec::new().into(),
            trace_token: None,
        },
        DistMessage::SpawnReply {
            request_id: local_ref.clone(),
            to: local_pid.clone(),
            flags: SpawnReplyFlags::from_raw(0),
            result: SpawnResult::Spawned(local_pid.clone()),
            trace_token: None,
        },
        DistMessage::MonitorPExit {
            from: MonitorTarget::Pid(local_pid.clone()),
            to: local_pid,
            ref_: local_ref,
            reason: EtfTerm::Atom(atom("normal")),
        },
    ];

    for message in cases {
        let (tx, rx) = DistInbox::new_in_domain(domain.clone());
        let error = collect_dist_events(&message, &atoms, &tx, &peer)
            .expect_err("OTP external-only control role accepted a local identity");
        assert!(matches!(
            error,
            DistError::UnexpectedLocalControlIdentity { .. }
        ));
        assert!(rx.drain().is_empty());
    }
}

#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn stale_local_link_target_queues_noproc_without_addressing_a_resident_pid() {
    let domain = VmIdentityDomain::new();
    let atoms = Arc::new(AtomTable::default());
    let mut table = ProcessTable::new_in_domain(Arc::clone(&atoms), domain.clone());
    let resident = table.spawn(Default::default());
    let current = domain.wire_identity();
    let stale_creation = current.creation().wrapping_add(1);
    let stale = Pid::new(
        current.atom().clone(),
        resident.id(),
        resident.serial(),
        stale_creation,
    );
    let remote = pid("peer@host", 41, 5);
    let peer = NodeName::parse("peer@host").expect("valid peer node");
    let (tx, rx) = DistInbox::new_in_domain(domain);

    assert!(
        collect_dist_events(
            &DistMessage::Link {
                from: remote.clone(),
                to: stale.clone(),
            },
            &atoms,
            &tx,
            &peer,
        )
        .expect("stale local target is an admitted noproc case")
    );
    let events = rx.drain();
    let [DistEvent::Link { to, .. }] = events.as_slice() else {
        panic!("expected one link event");
    };
    assert!(
        to.local_parts(table.identity_domain()).is_none(),
        "stale target must not gain authority over the colliding resident"
    );

    apply_events_to_table(events, &mut table, &atoms);
    assert!(table.get(&resident).is_some());
    assert_eq!(
        table.take_pending_dist_relationship_noprocs(),
        vec![PendingDistRelationshipNoproc::Link {
            local: dreamvm_term::Pid::external(stale),
            remote: dreamvm_term::Pid::external(remote),
        }]
    );
}

#[test]
fn altact_exit_retains_exact_current_semantic_sender_authority() {
    let domain = VmIdentityDomain::new();
    let local_from = domain.mint_pid(51, 0).expect("valid local sender");
    let local_to = domain.mint_pid(53, 0).expect("valid local target");
    let peer = NodeName::parse("peer@host").expect("valid peer node");
    let (tx, rx) = DistInbox::new_in_domain(domain.clone());

    assert!(
        collect_dist_events(
            &DistMessage::AltactSigSend {
                from: local_from.to_erly(),
                to: AltactTarget::Pid(local_to.to_erly()),
                is_exit: true,
                prio: false,
                payload: EtfTerm::Atom(atom("normal")),
                trace_token: None,
            },
            &Arc::new(AtomTable::default()),
            &tx,
            &peer,
        )
        .expect("semantic sender may name the receiving VM")
    );
    let events = rx.drain();
    let [DistEvent::Exit { from, .. }] = events.as_slice() else {
        panic!("expected one exit event");
    };
    assert!(
        from.local_parts(&domain).is_some(),
        "a trapped EXIT must expose an exact-current From with local authority"
    );
}

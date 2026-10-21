//! Selected inbound exit-reason and sequence-token ownership coverage.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::collect_dist_events;
use dreamvm_resources::{DistEvent, DistInbox, DistMonitorObject, SelectedEtfExitReason};
use dreamvm_term::{NodeIdentityReservation, VmIdentityDomain};
use erly_erldist_tokio::{DistMessage, MonitorTarget};
use erly_etf::{Export, Term};
use erly_symbols::{Atom, NodeName, Pid, Ref};

fn distributed_inbox(
    node: &str,
) -> (
    dreamvm_resources::DistInboxSender,
    dreamvm_resources::DistInboxReceiver,
) {
    let domain = VmIdentityDomain::new();
    let owner = domain
        .begin_distribution_incarnation()
        .expect("fresh test domain");
    let mut reservation =
        NodeIdentityReservation::exact(NodeName::parse(node).expect("valid node name"), 7)
            .expect("test identity is unique");
    domain
        .activate_distribution(&owner, &mut reservation)
        .expect("activate test identity");
    DistInbox::new_in_domain(domain)
}

fn local_pid(node: &str, id: u32) -> Pid {
    Pid::new(Atom::from_utf8(node.as_bytes()).unwrap(), id, 0, 7)
}

fn remote_pid(id: u32) -> Pid {
    Pid::new(Atom::known("peer@host"), id, 0, 3)
}

fn trace_token() -> Term {
    Term::Tuple(vec![
        Term::SmallInteger(0x27),
        Term::Export(Export {
            module: Atom::known("lists"),
            function: Atom::known("reverse"),
            arity: 1,
        }),
        Term::Integer(12),
        Term::Pid(remote_pid(9)),
        Term::Integer(11),
    ])
}

#[test]
fn exit_retains_rootless_sentinel_and_typed_token_at_fifo_head() {
    let atoms = Arc::new(AtomTable::default());
    let (sender, receiver) = distributed_inbox("dream-exit@host");
    let destination = local_pid("dream-exit@host", 4);
    let message = DistMessage::Exit {
        from: remote_pid(8),
        to: destination.clone(),
        reason: Term::Atom(Atom::known("normal")),
        trace_token: Some(trace_token()),
    };

    assert!(
        collect_dist_events(
            &message,
            &atoms,
            &sender,
            &NodeName::parse("peer@host").unwrap(),
        )
        .expect("selected inbound exit compiles")
    );

    let DistEvent::Exit {
        to,
        envelope,
        link_exit,
        ..
    } = receiver.take_front().expect("one FIFO head")
    else {
        panic!("expected an exit event")
    };
    assert_eq!(to.to_erly(), destination);
    assert!(link_exit);
    assert!(envelope.reason().is_normal());
    assert!(envelope.has_trace_token());
    let (reason, token) = envelope.into_parts();
    assert!(reason.is_normal());
    let token = token.expect("the _TT opcode retains one typed token");
    let (label, metadata) = token.into_parts();
    assert_eq!(metadata.selected_serial_pair(), (11, 12));
    assert_eq!(
        (
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::Send),
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::Receive),
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::Print),
        ),
        (true, true, true)
    );
    assert_eq!(
        (
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::Timestamp),
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::MonotonicTimestamp),
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::StrictMonotonicTimestamp),
        ),
        (false, true, false)
    );
    let Some(dreamvm_resources::SeqTraceSender::Pid(sender)) = metadata.sender else {
        panic!("original typed token retains its process sender")
    };
    assert_eq!(sender.to_erly(), remote_pid(9));
    drop(
        label
            .prepare_plan()
            .expect("the token label remains buildable"),
    );
    assert!(receiver.take_front().is_none());
}

#[test]
fn monitor_exit_retains_arbitrary_reason_as_compiled_recipe() {
    let atoms = Arc::new(AtomTable::default());
    let node = "dream-down@host";
    let (sender, receiver) = distributed_inbox(node);
    let watcher = local_pid(node, 4);
    let monitor_ref = Ref::new(Atom::from_utf8(node.as_bytes()).unwrap(), 7, &[31])
        .expect("valid local monitor reference");
    let reason = Term::Tuple(vec![
        Term::Atom(Atom::known("shutdown")),
        Term::Export(Export {
            module: Atom::known("erlang"),
            function: Atom::known("self"),
            arity: 0,
        }),
    ]);
    let message = DistMessage::MonitorPExit {
        from: MonitorTarget::Pid(remote_pid(5)),
        to: watcher,
        ref_: monitor_ref,
        reason,
    };

    assert!(
        collect_dist_events(
            &message,
            &atoms,
            &sender,
            &NodeName::parse("peer@host").unwrap(),
        )
        .expect("selected monitor exit compiles")
    );

    let DistEvent::MonitorPExit { from, reason, .. } =
        receiver.take_front().expect("one FIFO head")
    else {
        panic!("expected a monitor-exit event")
    };
    assert!(matches!(from, DistMonitorObject::Pid(_)));
    let SelectedEtfExitReason::Abnormal(recipe) = reason else {
        panic!("the arbitrary reason must remain a compiled recipe")
    };
    drop(recipe.prepare_plan().expect("the reason remains buildable"));
    assert!(receiver.take_front().is_none());
}

#[test]
fn direct_kill_exit_stays_a_rootless_sentinel_without_token() {
    let atoms = Arc::new(AtomTable::default());
    let node = "dream-kill@host";
    let (sender, receiver) = distributed_inbox(node);
    let message = DistMessage::Exit2 {
        from: remote_pid(8),
        to: local_pid(node, 4),
        reason: Term::Atom(Atom::known("kill")),
        trace_token: None,
    };

    assert!(
        collect_dist_events(
            &message,
            &atoms,
            &sender,
            &NodeName::parse("peer@host").unwrap(),
        )
        .expect("selected direct exit compiles")
    );
    let DistEvent::Exit { envelope, .. } = receiver.take_front().expect("one FIFO head") else {
        panic!("expected an exit event")
    };
    assert!(envelope.reason().is_kill());
    assert!(!envelope.has_trace_token());
}

#[test]
fn exit_reason_larger_than_sixty_five_thousand_terms_arrives_intact() {
    let atoms = Arc::new(AtomTable::default());
    let node = "dream-large-exit@host";
    let (sender, receiver) = distributed_inbox(node);
    let reason = Term::List {
        elements: vec![Term::SmallInteger(0); 65_536],
        tail: Box::new(Term::Nil),
    };
    let message = DistMessage::Exit2 {
        from: remote_pid(8),
        to: local_pid(node, 4),
        reason,
        trace_token: None,
    };

    assert!(
        collect_dist_events(
            &message,
            &atoms,
            &sender,
            &NodeName::parse("peer@host").unwrap(),
        )
        .expect("a large exit reason is delivered")
    );
    let DistEvent::Exit { envelope, .. } = receiver.take_front().expect("one FIFO head") else {
        panic!("expected an exit event")
    };
    let (reason, token) = envelope.into_parts();
    assert!(token.is_none());
    let recipe = reason
        .into_recipe()
        .expect("the large reason is an abnormal reason recipe");
    let mut recipe_atoms = Vec::new();
    recipe
        .try_for_each_atom::<core::convert::Infallible>(|atom| {
            recipe_atoms.push(atom.as_str().to_owned());
            Ok(())
        })
        .unwrap();
    assert!(
        recipe_atoms.is_empty(),
        "the reason is the sender's list, not the malformed_reason fallback"
    );
    drop(
        recipe
            .prepare_plan()
            .expect("the large reason is buildable"),
    );
    assert!(receiver.take_front().is_none());
}

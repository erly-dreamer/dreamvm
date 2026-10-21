//! Selected inbound message recipe and sequence-token coverage.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::collect_dist_events;
use dreamvm_resources::{
    DistEvent, DistInbox, OwnedMessagePayload, SelectedEtfSeqTraceToken, SelectedMessageFrom,
    StagedToken,
};
use dreamvm_term::{NodeIdentityReservation, VmIdentityDomain};
use erly_erldist::AltactTarget;
use erly_erldist_tokio::DistMessage;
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

fn assert_compiled_message(message: dreamvm_resources::OwnedMessageEnvelope, priority: bool) {
    let (payload, token, observed_priority, from) = message.into_parts();
    assert_eq!(observed_priority, priority);
    assert_eq!(from, SelectedMessageFrom::Atom(Atom::known("peer@host")));
    let OwnedMessagePayload::Etf(payload) = payload else {
        panic!("selected inbound payload must remain a compiled ETF recipe")
    };
    let payload_plan = payload
        .prepare_plan()
        .expect("scheduler-local payload plan compiles");
    drop(payload_plan);

    let StagedToken::InstallEtf(token) = token else {
        panic!("wire token must remain typed until destination publication")
    };
    assert_compiled_token(token);
}

fn assert_compiled_token(token: SelectedEtfSeqTraceToken) {
    let (label, metadata) = token.into_parts();
    let label_plan = label
        .prepare_plan()
        .expect("scheduler-local token label plan compiles");
    drop(label_plan);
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
}

#[test]
fn send_retains_fun_payload_and_typed_trace_token_at_fifo_head() {
    let atoms = Arc::new(AtomTable::default());
    let (sender, receiver) = distributed_inbox("dream-send@host");
    let destination = local_pid("dream-send@host", 4);
    let message = DistMessage::Send {
        to: destination.clone(),
        message: Term::Export(Export {
            module: Atom::known("erlang"),
            function: Atom::known("self"),
            arity: 0,
        }),
        trace_token: Some(trace_token()),
    };

    assert!(
        collect_dist_events(
            &message,
            &atoms,
            &sender,
            &NodeName::parse("peer@host").unwrap(),
        )
        .expect("selected inbound send compiles")
    );

    let DistEvent::Send { to, message } = receiver.take_front().expect("one FIFO head") else {
        panic!("expected a pid send event")
    };
    assert_eq!(to.to_erly(), destination);
    assert_compiled_message(message, false);
    assert!(receiver.take_front().is_none());
}

#[test]
fn altact_alias_preserves_priority_and_compiled_payload() {
    let atoms = Arc::new(AtomTable::default());
    let (sender, receiver) = distributed_inbox("dream-alias@host");
    let alias = Ref::new(Atom::known("dream-alias@host"), 7, &[31]).expect("valid local alias");
    let message = DistMessage::AltactSigSend {
        from: remote_pid(8),
        to: AltactTarget::Alias(alias.clone()),
        is_exit: false,
        prio: true,
        payload: Term::Tuple(vec![Term::Atom(Atom::known("payload"))]),
        trace_token: Some(trace_token()),
    };

    assert!(
        collect_dist_events(
            &message,
            &atoms,
            &sender,
            &NodeName::parse("peer@host").unwrap(),
        )
        .expect("selected alternative-action send compiles")
    );

    let DistEvent::AliasSend {
        alias: observed,
        message,
    } = receiver.take_front().expect("one FIFO head")
    else {
        panic!("expected an alias send event")
    };
    assert_eq!(observed.to_erly(), alias);
    assert_compiled_message(message, true);
    assert!(receiver.take_front().is_none());
}

#[test]
fn send_larger_than_sixty_five_thousand_terms_is_delivered() {
    let atoms = Arc::new(AtomTable::default());
    let (sender, receiver) = distributed_inbox("dream-big-send@host");
    let destination = local_pid("dream-big-send@host", 4);
    let message = DistMessage::Send {
        to: destination.clone(),
        message: Term::List {
            elements: vec![Term::SmallInteger(1); 70_000],
            tail: Box::new(Term::Nil),
        },
        trace_token: None,
    };

    assert!(
        collect_dist_events(
            &message,
            &atoms,
            &sender,
            &NodeName::parse("peer@host").unwrap(),
        )
        .expect("a list of 70,000 terms is an ordinary message")
    );

    let DistEvent::Send { to, message } = receiver.take_front().expect("one FIFO head") else {
        panic!("expected a pid send event")
    };
    assert_eq!(to.to_erly(), destination);
    let (payload, ..) = message.into_parts();
    let OwnedMessagePayload::Etf(payload) = payload else {
        panic!("selected inbound payload must remain a compiled ETF recipe")
    };
    drop(payload.prepare_plan().expect("the large payload compiles"));
    assert!(receiver.take_front().is_none());
}

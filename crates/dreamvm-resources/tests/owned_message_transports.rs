//! Selected transport-carrier ownership and ordering coverage.

use dreamvm_resources::cross_sched::{Channel, CrossSchedSignal};
use dreamvm_resources::dist_inbox::{DistEvent, DistInbox};
use dreamvm_resources::native_message_inbox::NativeMessageInbox;
use dreamvm_resources::{
    OwnedMessageBuildRecipe, OwnedMessageEnvelope, OwnedMessagePayload, OwnedSeqTraceToken,
    SelectedMessageFrom, SeqTraceFlag, SocketRegistryAction, StagedToken,
};
use dreamvm_term::{OwnedTerm, Pid, Ref, VmIdentityDomain};
use erly_symbols::{Atom, Ref as ErlRef};

fn pid(id: u32) -> Pid {
    Pid::external(erly_symbols::Pid::new(Atom::known("peer@host"), id, 0, 1))
}

fn reference(id: u32) -> Ref {
    Ref::external(ErlRef::new(Atom::known("peer@host"), 1, &[id]).unwrap())
}

fn message(tag: &'static str, token: StagedToken, priority: bool) -> OwnedMessageEnvelope {
    OwnedMessageEnvelope::new(
        OwnedTerm::portable_atom(Atom::known(tag)),
        token,
        priority,
        SelectedMessageFrom::Process(pid(2)),
    )
}

#[test]
fn cross_scheduler_message_retains_typed_token_metadata_and_fifo() {
    let target = pid(1);
    let source = pid(2);
    let token = OwnedSeqTraceToken::from_scalars(
        OwnedTerm::portable_atom(Atom::known("label")),
        11,
        12,
        true,
        false,
        true,
        false,
        true,
        false,
        Some(source.clone().into()),
    );
    let original = message("first", StagedToken::Install(token), true);
    let retained = original.clone();
    let (sender, receiver) = Channel::new();
    sender.send(CrossSchedSignal::Send {
        target: target.clone(),
        message: original,
    });
    sender.send(CrossSchedSignal::Send {
        target,
        message: message("second", StagedToken::Reset, false),
    });

    let drained = receiver.drain();
    let CrossSchedSignal::Send { message, .. } = &drained[0] else {
        panic!("first carrier must remain a message")
    };
    assert_eq!(
        message.payload().as_portable_atom().map(Atom::as_str),
        Some("first")
    );
    assert!(message.priority());
    let CrossSchedSignal::Send { message, .. } = &drained[1] else {
        panic!("second carrier must remain a message")
    };
    assert_eq!(
        message.payload().as_portable_atom().map(Atom::as_str),
        Some("second")
    );
    assert!(matches!(message.token(), StagedToken::Reset));

    drop(drained);
    let (payload, token, priority, from) = retained.into_parts();
    assert_eq!(from, SelectedMessageFrom::Process(source.clone()));
    let OwnedMessagePayload::Owned(payload) = payload else {
        panic!("ordinary send retains an owned graph")
    };
    assert_eq!(payload.as_portable_atom().map(Atom::as_str), Some("first"));
    assert!(priority);
    let StagedToken::Install(token) = token else {
        panic!("typed install token must survive the queue clone")
    };
    let sender = token.from().cloned();
    let (label, metadata) = token.into_parts();
    assert_eq!(label.as_portable_atom().map(Atom::as_str), Some("label"));
    assert_eq!(metadata.selected_serial_pair(), (11, 12));
    assert_eq!(
        (
            metadata.selected_flag(SeqTraceFlag::Send),
            metadata.selected_flag(SeqTraceFlag::Receive),
            metadata.selected_flag(SeqTraceFlag::Print),
        ),
        (true, false, true)
    );
    assert_eq!(
        (
            metadata.selected_flag(SeqTraceFlag::Timestamp),
            metadata.selected_flag(SeqTraceFlag::MonotonicTimestamp),
            metadata.selected_flag(SeqTraceFlag::StrictMonotonicTimestamp),
        ),
        (false, true, false)
    );
    assert_eq!(sender, Some(source.into()));
}

#[test]
fn native_recipe_clones_keep_exact_cancellation_identity_and_fifo() {
    let first = OwnedMessageEnvelope::from_recipe(
        OwnedMessageBuildRecipe::SocketRegistry {
            action: SocketRegistryAction::Add,
            socket: reference(20),
        },
        StagedToken::Preserve,
        false,
        SelectedMessageFrom::Process(pid(8)),
    );
    let queued = first.clone();
    let distinct = OwnedMessageEnvelope::from_recipe(
        OwnedMessageBuildRecipe::SocketRegistry {
            action: SocketRegistryAction::Add,
            socket: reference(20),
        },
        StagedToken::Preserve,
        false,
        SelectedMessageFrom::Process(pid(8)),
    );
    assert!(first.same_publication(&queued));
    assert!(!first.same_publication(&distinct));

    let inbox = NativeMessageInbox::new();
    let owner = pid(8);
    inbox.push(owner.clone(), first);
    inbox.push(owner, distinct);
    assert_eq!(
        inbox.remove_where(|entry| entry.message.same_publication(&queued)),
        1
    );
    assert_eq!(inbox.drain().len(), 1);
}

#[test]
fn prim_tty_recipe_retains_exact_reader_identity_and_delivery_metadata() {
    let reader_ref = reference(31);
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_term_owner, lease) = runtime
        .claim_term_domain_owner()
        .expect("fixture runtime claims one term domain");
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _roots| {
        let reader = builder.reference(reader_ref)?;
        builder.select_result(reader)
    })
    .expect("fixture reader reference plan");
    let (reader_token, retirement_incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        &lease,
        plan,
        |atom: Atom| -> Result<_, core::convert::Infallible> {
            Ok(dreamvm_term::atom_registry::intern(atom.as_str()))
        },
    )
    .expect("fixture reader reference owner");
    assert!(!retirement_incident);
    let expected_reader = dreamvm_etf::owned_to_etf(reader_token.clone())
        .expect("fixture reader reference is serializable");
    let tty = dreamvm_term::ResourceRef::from_erased(
        std::sync::Arc::new(TestResource),
        std::any::type_name::<TestResource>(),
    );
    let envelope = OwnedMessageEnvelope::from_recipe(
        OwnedMessageBuildRecipe::PrimTtySelect { tty, reader_token },
        StagedToken::Preserve,
        false,
        SelectedMessageFrom::Atom(Atom::known("system")),
    );
    assert!(matches!(envelope.token(), StagedToken::Preserve));
    assert!(!envelope.priority());
    let (payload, _, _, from) = envelope.into_parts();
    assert_eq!(from, SelectedMessageFrom::Atom(Atom::known("system")));
    let OwnedMessagePayload::Recipe(recipe) = payload else {
        panic!("prim_tty readiness must remain a destination recipe")
    };
    let OwnedMessageBuildRecipe::PrimTtySelect { reader_token, .. } = recipe.as_ref() else {
        panic!("prim_tty readiness must retain its reader token")
    };
    assert_eq!(
        dreamvm_etf::owned_to_etf(reader_token.clone())
            .expect("transported reader reference is serializable"),
        expected_reader
    );
}

#[derive(Debug)]
struct TestResource;

impl dreamvm_term::ErasedResource for TestResource {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[test]
fn distribution_message_variants_retain_destination_and_delivery_metadata() {
    let destination = pid(3);
    let registered = message("registered", StagedToken::Preserve, false);
    let alias = message("alias", StagedToken::Reset, true);
    let (sender, receiver) = DistInbox::new_in_domain(VmIdentityDomain::new());

    sender.push(DistEvent::Send {
        to: destination.clone(),
        message: message("pid", StagedToken::Reset, false),
    });
    sender.push(DistEvent::RegSend {
        to_name: "server".to_owned(),
        message: registered,
    });
    sender.push(DistEvent::AliasSend {
        alias: reference(9),
        message: alias,
    });

    let drained = receiver.drain();
    assert!(matches!(
        &drained[0],
        DistEvent::Send { to, message }
            if to == &destination && !message.priority()
    ));
    assert!(matches!(
        &drained[1],
        DistEvent::RegSend { to_name, message }
            if to_name == "server"
                && matches!(message.token(), StagedToken::Preserve)
    ));
    assert!(matches!(
        &drained[2],
        DistEvent::AliasSend { message, .. }
            if message.priority() && matches!(message.token(), StagedToken::Reset)
    ));
}

#[test]
fn native_inbox_discards_messages_for_pids_that_left_the_vm() {
    use dreamvm_resources::native_message_inbox::DrainDisposition;
    let inbox = NativeMessageInbox::new();
    inbox.push(pid(4), message("live", StagedToken::Preserve, false));
    inbox.push(pid(5), message("sibling", StagedToken::Preserve, false));
    inbox.push(pid(6), message("dead", StagedToken::Preserve, false));

    let taken = inbox.drain_where(|to| match to {
        to if to == &pid(4) => DrainDisposition::Take,
        to if to == &pid(5) => DrainDisposition::Leave,
        _ => DrainDisposition::Discard,
    });

    assert_eq!(taken.len(), 1);
    assert_eq!(inbox.len(), 1, "only the sibling's message stays queued");
    let remaining = inbox.drain_where(|_| true.into());
    assert_eq!(remaining[0].to, pid(5));
}

#[test]
fn native_inbox_cancellation_and_selective_drain_keep_exact_owners() {
    let inbox = NativeMessageInbox::new();
    let kept_owner = message("kept", StagedToken::Preserve, false);
    let retained_clone = kept_owner.clone();
    inbox.push(pid(4), kept_owner);
    inbox.push(pid(5), message("cancelled", StagedToken::Reset, false));
    inbox.push_registered(
        Atom::known("server"),
        message("registered", StagedToken::Preserve, false),
    );

    assert_eq!(inbox.remove_where(|entry| entry.to == pid(5)), 1);
    let drained = inbox.drain_where(|to| (to == &pid(4)).into());
    assert_eq!(drained.len(), 1);
    assert_eq!(
        drained[0]
            .message
            .payload()
            .as_portable_atom()
            .map(Atom::as_str),
        Some("kept")
    );
    let registered = inbox.drain_registered_where(|name| name.as_str() == "server");
    assert_eq!(registered.len(), 1);
    assert_eq!(
        registered[0]
            .message
            .payload()
            .as_portable_atom()
            .map(Atom::as_str),
        Some("registered")
    );

    drop(drained);
    assert_eq!(
        retained_clone
            .payload()
            .as_portable_atom()
            .map(Atom::as_str),
        Some("kept")
    );
}

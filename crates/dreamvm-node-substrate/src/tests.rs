//! Unit tests for `DreamSubstrateTx` and its `HostOp` values.
//!
//! These stay at the transmitter boundary: one operation in, one typed effect
//! out. Reply-shape assertions are anchored to OTP `gen.erl:240-282`:
//!
//! - local path: caller does `receive {Mref, Reply}` -> reply is `{Mref, Reply}`
//! - alias path (OTP 24+): the caller matches the complete received tag,
//!   including `gen_server:multi_call/4`'s
//!   `[[alias | AliasRef] | MonitorRef]` tag

use std::cell::Cell;
use std::sync::Arc;
use std::sync::mpsc;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::{PidGenerator, ProcessTable};
use dreamvm_term::{OwnedTerm, VmIdentityDomain, VmIdentityRuntimeOwner};
use erly_etf::Term as EtfTerm;
use erly_node_substrate::{
    GenCallEnvelope, GenCallTag, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
};
use erly_symbols::{Atom, MonitorTarget, NodeName, Pid as ErlPid, Ref as ErlRef};

use crate::{
    DreamSubstrateTx, HostMonitorTarget, HostOp, HostOpSender, ResidentHostOp,
    SelectedHostSendPreparation, SelectedHostSendSource, SendDest, SubstrateError,
};

// ---------------------------------------------------------------------------
// fixtures
// ---------------------------------------------------------------------------

const NODE: &str = "dream@host";

thread_local! {
    /// The creation selected for the current test's identity domain.
    ///
    /// Tests run concurrently and deliberately use the same node name.
    /// `NodeIdentityReservation::select` therefore advances past any live
    /// `(node, creation)` pair instead of always selecting the requested floor.
    static TEST_CREATION: Cell<u32> = const { Cell::new(4) };
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn test_pid(id: u32) -> ErlPid {
    TEST_CREATION.with(|creation| ErlPid::new(atom(NODE), id, 0, creation.get()))
}

fn test_ref(id: u32) -> ErlRef {
    TEST_CREATION
        .with(|creation| ErlRef::new(atom(NODE), creation.get(), &[id, 0, 0]).expect("valid ref"))
}

fn alias_tag(alias_ref: &ErlRef) -> EtfTerm {
    EtfTerm::List {
        elements: vec![EtfTerm::Atom(Atom::known("alias"))],
        tail: Box::new(EtfTerm::Reference(alias_ref.clone())),
    }
}

/// A substrate wired to a fresh channel; returns the Tx + the drain-side
/// receiver so a test can assert on what was pushed.
fn substrate() -> (SubstrateFixture, mpsc::Receiver<HostOp>) {
    let (tx, rx) = mpsc::channel();
    let atom_table = Arc::new(AtomTable::new(1024));
    let identity_domain = dreamvm_term::VmIdentityDomain::new();
    let incarnation = identity_domain
        .begin_distribution_incarnation()
        .expect("begin substrate test incarnation");
    let mut reservation = dreamvm_term::NodeIdentityReservation::select(
        erly_symbols::NodeName::parse(NODE).expect("valid test node"),
        0,
    );
    TEST_CREATION.with(|creation| creation.set(reservation.wire_identity().creation()));
    identity_domain
        .activate_distribution(&incarnation, &mut reservation)
        .expect("activate substrate test identity");
    drop(incarnation);
    let mut table = ProcessTable::new_in_domain(atom_table.clone(), identity_domain.clone());
    let candidate = table
        .reserve_direct_process(dreamvm_process::SpawnOpts::default())
        .unwrap();
    let pid = candidate.publish(&mut table);
    let sender = HostOpSender::without_wake_in_domain(tx, identity_domain)
        .with_pid_directory(table.pid_directory_handle());
    let inner = DreamSubstrateTx::with_resident_bootstrap_pid(sender, table.arc_pid_gen(), pid);
    (SubstrateFixture { inner, table }, rx)
}

/// Keep the actual resident and its term-domain authority alive for each probe.
struct SubstrateFixture {
    inner: DreamSubstrateTx,
    table: ProcessTable,
}
impl std::ops::Deref for SubstrateFixture {
    type Target = DreamSubstrateTx;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}
impl std::ops::DerefMut for SubstrateFixture {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}
impl SubstrateFixture {
    fn materialize(&self, mut source: SelectedHostSendSource) -> OwnedTerm {
        use dreamvm_term::{RegionSetFragmentInstallVHeapBase, RegionSetOwner, TermBuildRootMap};
        let SelectedHostSendPreparation::Ready {
            owned,
            plan,
            retirement_incident,
        } = source.prepare()
        else {
            panic!("the existing semantic source must prepare");
        };
        assert!(
            owned.is_empty(),
            "these ETF probes contribute no detached roles"
        );
        assert!(!retirement_incident);
        let lease = self.table.term_domain_lease();
        let mut owner = RegionSetOwner::new_empty(lease).unwrap();
        let plan = plan
            .prepare_same_vm_process_term_build(
                |atom| {
                    Ok::<_, std::convert::Infallible>(dreamvm_term::atom_registry::intern_atom(
                        &atom,
                    ))
                },
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
            )
            .unwrap();
        let commit = owner
            .install_prepared_term_build(
                lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 0,
                    old_binary_words: 0,
                },
                plan,
            )
            .unwrap();
        let mut detach_retirement = None;
        let detached = owner.detach_term(lease, commit.exported_root, &mut detach_retirement);
        drop(owner);
        if let Some(cancellation) = detach_retirement {
            cancellation
                .retire()
                .expect("host source detach cancellation retires after owner use");
        }
        detached
            .result
            .expect("exact resident detach")
            .into_owned()
            .expect("selected owned publication")
    }
    fn observe_send(&self, op: HostOp) -> ObservedHostOp {
        match op {
            HostOp::Resident { subject, op, .. } => match *op {
                ResidentHostOp::SendSource { dest, source } => ObservedHostOp::Send {
                    from: subject,
                    dest,
                    msg: self.materialize(source),
                },
                other => ObservedHostOp::Other(format!("{other:?}")),
            },
            other => ObservedHostOp::Other(format!("{other:?}")),
        }
    }
}
enum ObservedHostOp {
    Send {
        from: dreamvm_term::Pid,
        dest: SendDest,
        msg: OwnedTerm,
    },
    Other(String),
}
impl std::fmt::Debug for ObservedHostOp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Send { from, dest, msg } => formatter
                .debug_struct("Send")
                .field("from", from)
                .field("dest", dest)
                .field("msg", msg)
                .finish(),
            Self::Other(message) => formatter.write_str(message),
        }
    }
}
fn wire(value: OwnedTerm) -> EtfTerm {
    dreamvm_etf::owned_to_etf(value).unwrap()
}

#[test]
fn supervised_panic_messages_keep_host_effect_fifo_order() {
    use dreamvm_resources::RustPanicMessage;

    use crate::{ResidentHostOp, SupervisedHostTaskOutcome, SupervisedHostTaskRole};

    let domain = VmIdentityDomain::new();
    let atom_table = Arc::new(AtomTable::default());
    let mut table = ProcessTable::new_in_domain(atom_table, domain.clone());
    let pid = table
        .reserve_direct_process(dreamvm_process::SpawnOpts::default())
        .unwrap()
        .publish(&mut table);
    let generation = table
        .pid_directory_handle()
        .directory_generation(&pid)
        .expect("the selected host-effect subject is current");
    let (tx, rx) = mpsc::channel();
    let sender = HostOpSender::without_wake_in_domain(tx, domain);

    for message in ["first panic", "second panic"] {
        sender
            .send(HostOp::Resident {
                subject: pid.clone(),
                generation,
                op: Box::new(ResidentHostOp::SupervisedHostTaskStopped {
                    role: SupervisedHostTaskRole::TerminalProducer,
                    outcome: SupervisedHostTaskOutcome::Panicked {
                        message: RustPanicMessage::new(message),
                    },
                }),
            })
            .expect("the exact panic outcome enters the host lane");
    }

    let received = [rx.recv().unwrap(), rx.recv().unwrap()].map(|op| match op {
        HostOp::Resident { op, .. } => match *op {
            ResidentHostOp::SupervisedHostTaskStopped {
                outcome: SupervisedHostTaskOutcome::Panicked { message },
                ..
            } => message,
            other => panic!("expected one supervised panic outcome, got {other:?}"),
        },
        other => panic!("expected one supervised panic outcome, got {other:?}"),
    });
    assert_eq!(received[0].as_str(), "first panic");
    assert_eq!(received[1].as_str(), "second panic");
}

#[test]
fn selected_hosted_exit_ready_drop_publishes_one_completion_terminal() {
    use crate::{HostEffectLane, SelectedHostedExitReady};

    let identity_domain = VmIdentityDomain::new();
    let pid = identity_domain
        .mint_pid(37, 0)
        .expect("the selected fixture mints one local pid");
    let (tx, rx) = mpsc::channel();
    let sender = HostOpSender::without_wake_in_domain(tx, identity_domain);
    let mut ready = SelectedHostedExitReady {
        reason: Some(dreamvm_term::OwnedTerm::portable_atom(Atom::known(
            "shutdown",
        ))),
        lane: Some(HostEffectLane::Trusted(sender)),
        pid: pid.clone(),
    };

    let reason = ready.take_reason();
    assert_eq!(
        reason.as_portable_atom().map(erly_symbols::Atom::as_str),
        Some("shutdown")
    );
    drop(ready);

    assert!(matches!(
        rx.recv().expect("the guard publishes its completion"),
        HostOp::CompleteHostedExitOwned { pid: completed } if completed == pid
    ));
    assert!(rx.try_recv().is_err(), "the completion is published once");
}

// ---------------------------------------------------------------------------
// reply_gen_call -- the crux
// ---------------------------------------------------------------------------

#[test]
fn reply_gen_call_mref_builds_two_tuple_with_bare_ref() {
    // OTP local path: `receive {Mref, Reply}`. The reply term is the 2-tuple
    // `{Mref, Reply}` with the bare reference as the first element.
    let (mut sub, rx) = substrate();
    let caller = test_pid(7);
    let mref = test_ref(42);
    let envelope = GenCallEnvelope {
        from_pid: caller.clone(),
        tag: GenCallTag::Mref(mref.clone()),
        request: EtfTerm::Atom(atom("ignored")),
    };

    sub.reply_gen_call(&envelope, EtfTerm::Atom(atom("pong")))
        .expect("reply queues");

    let (from, to, msg) = match sub.observe_send(rx.try_recv().unwrap()) {
        ObservedHostOp::Send {
            from,
            dest: SendDest::LocalPid(to),
            msg,
        } => (from, to, msg),
        other => panic!("expected exact local reply, got {other:?}"),
    };
    assert_eq!(from, sub.send_from());
    assert_eq!(to.to_erly(), caller);
    assert_eq!(
        wire(msg),
        EtfTerm::Tuple(vec![EtfTerm::Reference(mref), EtfTerm::Atom(atom("pong"))])
    );
}

#[test]
fn reply_gen_call_local_alias_routes_to_the_alias_ref() {
    // OTP 24+ path: `receive {[alias | Mref], Reply}`. The reply term is the
    // 2-tuple whose first element is the improper list `[alias | Mref]`, not
    // the bare ref -- the caller pattern-matches the whole cons.
    //
    // A local alias tag routes to the alias ref, not the caller pid:
    // OTP `gen:reply` does `Alias ! {Tag, Reply}` regardless of caller locality,
    // so the reply must go through the alias registry (a live pid alias -> its
    // owner; a channel alias -> the off-VM caller's channel; unregistered ->
    // drop) rather than shortcutting to the caller's mailbox.
    let (mut sub, rx) = substrate();
    let caller = test_pid(9);
    let mref = test_ref(99);
    let envelope = GenCallEnvelope {
        from_pid: caller.clone(),
        tag: GenCallTag::Alias {
            alias_ref: mref.clone(),
            reply_tag: alias_tag(&mref),
        },
        request: EtfTerm::Nil,
    };

    sub.reply_gen_call(&envelope, EtfTerm::SmallInteger(5))
        .expect("reply queues");

    let msg = match sub.observe_send(rx.try_recv().expect("a HostOp was pushed")) {
        ObservedHostOp::Send {
            dest: SendDest::LocalAliasRef { alias_ref },
            msg,
            ..
        } => {
            assert_eq!(alias_ref.to_erly(), mref, "routes to the local alias ref");
            msg
        }
        other => panic!("expected ObservedHostOp::Send to a LocalAliasRef, got {other:?}"),
    };

    assert_eq!(
        wire(msg),
        EtfTerm::Tuple(vec![alias_tag(&mref), EtfTerm::SmallInteger(5)])
    );
}

#[test]
fn direct_reply_etf_preserves_the_complete_multi_call_alias_tag() {
    let (mut sub, rx) = substrate();
    let caller = test_pid(9);
    let alias = test_ref(99);
    let monitor = test_ref(100);
    let full_tag = EtfTerm::List {
        elements: vec![alias_tag(&alias)],
        tail: Box::new(EtfTerm::Reference(monitor)),
    };
    let tag_source = SelectedHostSendSource::from_etf(&full_tag, &sub.identity_domain).unwrap();
    let tag = sub.materialize(tag_source);
    let reply_to = dreamvm_messaging::ReplyTo::from_selected_parts(
        sub.identity_domain.classify_pid(caller, None).unwrap(),
        sub.identity_domain
            .classify_ref(alias.clone(), None)
            .unwrap(),
        tag,
        true,
    );
    sub.reply_etf(reply_to, EtfTerm::Integer(42))
        .expect("raw reply queues");
    let msg = match sub.observe_send(rx.try_recv().unwrap()) {
        ObservedHostOp::Send {
            dest: SendDest::LocalAliasRef { alias_ref },
            msg,
            ..
        } => {
            assert_eq!(alias_ref.to_erly(), alias);
            msg
        }
        other => panic!("expected exact alias reply, got {other:?}"),
    };
    assert_eq!(
        wire(msg),
        EtfTerm::Tuple(vec![full_tag, EtfTerm::SmallInteger(42)])
    );
}

/// A pid on a different node -- a remote `'$gen_call'` caller (e.g. an OTP
/// peer's `net_adm:ping` reaching the native `net_kernel` host over dist).
fn remote_pid(id: u32) -> ErlPid {
    ErlPid::new(atom("peer@host"), id, 0, 0)
}

/// A ref minted on a different node -- the alias an OTP 24+ remote `gen:call`
/// registers; `ref.node()` names the peer the reply dials.
fn remote_ref(id: u32) -> ErlRef {
    ErlRef::new(atom("peer@host"), 0, &[id, 0, 0]).expect("valid ref")
}

#[test]
fn reply_gen_call_remote_alias_routes_over_dist_as_alias_send() {
    // A remote caller cannot be answered with a local mailbox enqueue: the
    // reply must ride dist back. For an OTP 24+ alias tag, that is a
    // DOP_ALIAS_SEND to the Mref alias on the caller's node (OTP gen:reply/2).
    // Without this, an inbound `net_adm:ping` to the native net_kernel host
    // hangs forever (the bug this lane fixes).
    let (mut sub, rx) = substrate();
    let mref = remote_ref(42);
    let monitor_ref = remote_ref(43);
    let reply_tag = EtfTerm::List {
        elements: vec![alias_tag(&mref)],
        tail: Box::new(EtfTerm::Reference(monitor_ref.clone())),
    };
    let envelope = GenCallEnvelope {
        from_pid: remote_pid(7),
        tag: GenCallTag::Alias {
            alias_ref: mref.clone(),
            reply_tag: reply_tag.clone(),
        },
        request: EtfTerm::Tuple(vec![
            EtfTerm::Atom(atom("is_auth")),
            EtfTerm::Atom(atom("n")),
        ]),
    };

    sub.reply_gen_call(&envelope, EtfTerm::Atom(atom("yes")))
        .expect("reply queues");

    let msg = match sub.observe_send(rx.try_recv().expect("a HostOp was pushed")) {
        ObservedHostOp::Send {
            dest: SendDest::AliasRef { alias_ref },
            msg,
            ..
        } => {
            assert_eq!(alias_ref.node_atom(), atom("peer@host"));
            assert_eq!(alias_ref.to_erly(), mref, "alias is the gen:call Mref");
            msg
        }
        other => panic!(
            "expected ObservedHostOp::Send AliasRef for a remote alias caller, got {other:?}"
        ),
    };

    assert_eq!(
        wire(msg),
        EtfTerm::Tuple(vec![reply_tag, EtfTerm::Atom(atom("yes"))])
    );
}

#[test]
fn reply_gen_call_remote_mref_routes_over_dist_as_remote_pid_send() {
    // A remote caller with a bare-Mref tag (the pre-alias gen:call shape) gets
    // a DOP_SEND to the caller pid carrying `{Mref, Reply}` (OTP gen:reply/2's
    // `To ! {Tag, Reply}`).
    let (mut sub, rx) = substrate();
    let caller = remote_pid(9);
    let envelope = GenCallEnvelope {
        from_pid: caller.clone(),
        tag: GenCallTag::Mref(remote_ref(99)),
        request: EtfTerm::Atom(atom("nodename")),
    };

    sub.reply_gen_call(&envelope, EtfTerm::Atom(atom("dream@host")))
        .expect("reply queues");

    match sub.observe_send(rx.try_recv().expect("a HostOp was pushed")) {
        ObservedHostOp::Send {
            dest: SendDest::RemotePid(p),
            ..
        } => assert_eq!(
            p.to_erly(),
            caller,
            "remote-mref reply targets the caller pid over dist"
        ),
        other => panic!(
            "expected ObservedHostOp::Send RemotePid for a remote mref caller, got {other:?}"
        ),
    }
}

// ---------------------------------------------------------------------------
// reply_spawn_request -- retained transport authority
// ---------------------------------------------------------------------------

#[test]
fn reply_spawn_request_consumes_the_retained_peer_exactly_once() {
    let (mut sub, rx) = substrate();
    let request_ref = remote_ref(140);
    let requester = remote_pid(141);
    let peer_node = NodeName::parse("carrier@host").expect("valid peer node");
    sub.remember_spawn_request_peer(request_ref.clone(), peer_node.clone());

    sub.reply_spawn_request(
        &request_ref,
        &requester,
        SpawnResponse::Refused {
            reason: atom("not_supported"),
        },
    )
    .expect("first reply queues");

    match rx.try_recv().expect("first reply publishes one effect") {
        HostOp::SpawnReply {
            peer_node: actual_peer,
            request_ref: actual_ref,
            requester: actual_requester,
            ..
        } => {
            assert_eq!(actual_peer, peer_node);
            assert_eq!(actual_ref.to_erly(), request_ref);
            assert_eq!(actual_requester.to_erly(), requester);
        }
        other => panic!("expected HostOp::SpawnReply, got {other:?}"),
    }

    sub.reply_spawn_request(
        &request_ref,
        &requester,
        SpawnResponse::Refused {
            reason: atom("duplicate"),
        },
    )
    .expect("duplicate reply is an infallible no-op");
    assert!(
        matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "a consumed request cannot publish a second spawn reply"
    );
}

#[test]
fn reply_spawn_request_for_unknown_ref_is_an_infallible_noop() {
    let (mut sub, rx) = substrate();

    sub.reply_spawn_request(
        &remote_ref(142),
        &remote_pid(143),
        SpawnResponse::Refused {
            reason: atom("unknown"),
        },
    )
    .expect("unknown request is an infallible no-op");

    assert!(
        matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "an unknown request has no carrying-peer authority to publish"
    );
}

#[test]
fn reply_spawn_request_for_pruned_ref_is_an_infallible_noop() {
    let (mut sub, rx) = substrate();
    let request_ref = remote_ref(144);
    sub.remember_spawn_request_peer(
        request_ref.clone(),
        NodeName::parse("disconnected@host").expect("valid peer node"),
    );
    sub.forget_spawn_request_peer(&request_ref);

    sub.reply_spawn_request(
        &request_ref,
        &remote_pid(145),
        SpawnResponse::Refused {
            reason: atom("disconnected"),
        },
    )
    .expect("pruned request is an infallible no-op");

    assert!(
        matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "a pruned request has no carrying-peer authority to publish"
    );
}

// ---------------------------------------------------------------------------
// the channel push contract
// ---------------------------------------------------------------------------

#[test]
fn send_pushes_local_pid_dest() {
    let (mut sub, rx) = substrate();
    let target = test_pid(3);
    sub.send(
        SendTarget::LocalPid(target.clone()),
        EtfTerm::Atom(atom("hi")),
    )
    .expect("send queues");
    match sub.observe_send(rx.try_recv().expect("pushed")) {
        ObservedHostOp::Send {
            dest: SendDest::LocalPid(p),
            ..
        } => assert_eq!(p.to_erly(), target),
        other => panic!("expected ObservedHostOp::Send LocalPid, got {other:?}"),
    }
}

#[test]
fn send_routes_aliases_by_the_reference_incarnation() {
    let (mut sub, rx) = substrate();
    let wire = sub.identity_domain.wire_identity();
    let local = ErlRef::new(wire.atom().clone(), wire.creation(), &[40, 0, 0])
        .expect("valid current-incarnation ref");
    sub.send(
        SendTarget::AliasRef {
            peer_node: NodeName::parse(NODE).unwrap(),
            alias_ref: local.clone(),
        },
        EtfTerm::Atom(atom("local")),
    )
    .expect("local alias send queues");
    match sub.observe_send(rx.try_recv().expect("local alias effect")) {
        ObservedHostOp::Send {
            dest: SendDest::LocalAliasRef { alias_ref },
            ..
        } => assert_eq!(alias_ref.to_erly(), local),
        other => panic!("expected local alias routing, got {other:?}"),
    }

    let remote = remote_ref(41);
    sub.send(
        SendTarget::AliasRef {
            peer_node: NodeName::parse("peer@host").unwrap(),
            alias_ref: remote.clone(),
        },
        EtfTerm::Atom(atom("remote")),
    )
    .expect("remote alias send queues");
    match sub.observe_send(rx.try_recv().expect("remote alias effect")) {
        ObservedHostOp::Send {
            dest: SendDest::AliasRef { alias_ref },
            ..
        } => assert_eq!(alias_ref.to_erly(), remote),
        other => panic!("expected remote alias routing, got {other:?}"),
    }
}

#[test]
fn send_classifies_nested_etf_identities_against_the_substrate_vm() {
    let (mut sub, rx) = substrate();
    let domain = sub.identity_domain.clone();
    let current_pid = test_pid(31);
    let current_ref = test_ref(32);
    let stale_pid = ErlPid::new(atom(NODE), 33, 0, 1);
    let foreign_ref = ErlRef::new(atom("peer@host"), 2, &[34, 0, 0]).expect("valid foreign ref");
    let message = EtfTerm::Tuple(vec![
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(current_pid),
            EtfTerm::Reference(current_ref),
        ]),
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(stale_pid),
            EtfTerm::Reference(foreign_ref),
        ]),
    ]);

    sub.send(SendTarget::LocalPid(test_pid(3)), message)
        .expect("send queues");
    let msg = match sub.observe_send(rx.try_recv().expect("pushed")) {
        ObservedHostOp::Send { msg, .. } => msg,
        other => panic!("expected ObservedHostOp::Send, got {other:?}"),
    };

    #[derive(Default)]
    struct Identities {
        pids: Vec<dreamvm_term::Pid>,
        refs: Vec<dreamvm_term::Ref>,
    }
    impl dreamvm_term::OwnedTermVisitor for Identities {
        type Error = std::convert::Infallible;
        fn visit(&mut self, event: dreamvm_term::OwnedTermVisitEvent) -> Result<(), Self::Error> {
            match event {
                dreamvm_term::OwnedTermVisitEvent::Pid(pid) => self.pids.push(pid),
                dreamvm_term::OwnedTermVisitEvent::Reference(reference) => {
                    self.refs.push(reference)
                }
                _ => {}
            }
            Ok(())
        }
    }
    let mut identities = Identities::default();
    assert!(msg.visit_consuming(&mut identities).is_ok());
    assert_eq!(identities.pids.len(), 2);
    assert_eq!(identities.refs.len(), 2);
    assert!(identities.pids[0].local_parts(&domain).is_some());
    assert!(identities.refs[0].local_parts(&domain).is_some());
    assert!(!identities.pids[1].is_internal());
    assert!(!identities.refs[1].is_internal());
}

#[test]
fn send_rejects_an_oversized_exact_current_identity_before_queueing() {
    let (mut sub, rx) = substrate();
    let oversized = EtfTerm::Pid(test_pid(1 << 28));

    let error = sub
        .send(SendTarget::LocalPid(test_pid(3)), oversized)
        .expect_err("an oversized exact-current pid must fail classification");

    assert!(matches!(error, SubstrateError::TermConversion(_)));
    assert!(
        matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "conversion failure must not publish a partial host effect"
    );
}

#[test]
fn send_carries_the_host_self_pid_as_from() {
    // The I/O host replies `{io_reply, ...}` via a send, so
    // The resident send must carry the host's own pid as the dist `From`. The Tx
    // records the host's self-pid on its first `spawn_local` (what
    // `IoHost::with_substrate` does) and stamps every subsequent `send` with it.
    let (mut sub, rx) = substrate();
    let (self_pid, _mailbox) = sub
        .spawn_local(SpawnOptions::default())
        .expect("host spawns its self-pid");

    sub.send(
        SendTarget::RemotePid(test_pid(99)),
        EtfTerm::Atom(atom("io_reply")),
    )
    .expect("send queues");

    // spawn_local pushed no HostOp (the slot wiring is the drive task's job);
    // the send is the only queued op.
    match sub.observe_send(rx.try_recv().expect("send pushed a HostOp")) {
        ObservedHostOp::Send { from, .. } => assert_eq!(
            from.to_erly(),
            self_pid,
            "The resident send must carry the host's own pid as the dist From"
        ),
        other => panic!("expected ObservedHostOp::Send, got {other:?}"),
    }
}

#[test]
fn scheduler_wired_spawn_carries_the_joined_pid_reservation() {
    let identity_domain = VmIdentityDomain::new();
    let atom_table = Arc::new(AtomTable::new(1024));
    let table = ProcessTable::new_in_domain(Arc::clone(&atom_table), identity_domain.clone());
    table.set_max_processes(1);
    let (host_tx, _host_rx) = mpsc::channel();
    let sender = HostOpSender::without_wake_in_domain(host_tx, identity_domain)
        .with_pid_directory(table.pid_directory_handle());
    let mut substrate = DreamSubstrateTx::new(sender, table.arc_pid_gen());

    let (first_pid, first_mailbox) = substrate
        .spawn_local(SpawnOptions::default())
        .expect("first host PID reservation");
    assert!(matches!(
        substrate.spawn_local(SpawnOptions::default()).unwrap_err(),
        SubstrateError::ProcessLimitReached
    ));
    assert!(
        !table.live_set_handle().contains(
            &table
                .identity_domain()
                .classify_pid(first_pid, None)
                .expect("reserved host PID belongs to the table VM")
        ),
        "a carried reservation remains private until a table installs it"
    );

    drop(first_mailbox);
    let (replacement_pid, mut replacement_mailbox) = substrate
        .spawn_local(SpawnOptions::default())
        .expect("dropping the mailbox returns its +P slot");
    let reservation = replacement_mailbox
        .take_fresh_pid_reservation()
        .expect("scheduler-wired mailbox carries the move-only reservation");
    assert_eq!(reservation.pid().to_erly(), replacement_pid);
}

#[test]
fn resident_bootstrap_spawn_reuses_the_installed_pid_without_double_admission() {
    let identity_domain = VmIdentityDomain::new();
    let atom_table = Arc::new(AtomTable::new(1024));
    let mut table = ProcessTable::new_in_domain(Arc::clone(&atom_table), identity_domain.clone());
    table.set_max_processes(1);
    let resident = table
        .reserve_direct_process(dreamvm_process::SpawnOpts::default())
        .unwrap()
        .publish(&mut table);
    let (host_tx, _host_rx) = mpsc::channel();
    let sender = HostOpSender::without_wake_in_domain(host_tx, identity_domain)
        .with_pid_directory(table.pid_directory_handle());
    let mut substrate = DreamSubstrateTx::with_resident_bootstrap_pid(
        sender,
        table.arc_pid_gen(),
        resident.clone(),
    );

    let (bootstrap_pid, mut mailbox) = substrate
        .spawn_local_named(atom("resident_host"), SpawnOptions::default())
        .expect("the resident host constructor reuses its installed PID");
    assert_eq!(bootstrap_pid, resident.to_erly());
    assert!(mailbox.take_fresh_pid_reservation().is_none());
    assert!(matches!(
        substrate.spawn_local(SpawnOptions::default()).unwrap_err(),
        SubstrateError::ProcessLimitReached
    ));
}

#[test]
fn exit_carries_the_host_self_pid_as_from() {
    let (mut sub, rx) = substrate();
    let (self_pid, _mailbox) = sub
        .spawn_local(SpawnOptions::default())
        .expect("host spawns its self-pid");
    let target = test_pid(99);

    sub.exit(target.clone(), EtfTerm::Atom(atom("shutdown")))
        .expect("exit queues");

    match rx.try_recv().expect("exit pushed a HostOp") {
        HostOp::Resident {
            subject: from, op, ..
        } => match *op {
            ResidentHostOp::ExitSource { to, .. } => {
                assert_eq!(
                    from.to_erly(),
                    self_pid,
                    "exit signals retain their real sender"
                );
                assert_eq!(to.to_erly(), target);
            }
            other => panic!("expected HostOp::Exit, got {other:?}"),
        },
        other => panic!("expected HostOp::Exit, got {other:?}"),
    }
}

#[test]
fn spawn_local_named_pushes_register_and_resolves_via_whereis() {
    let (mut sub, rx) = substrate();
    let name = atom("file_server_2");
    let (pid, _mailbox) = sub
        .spawn_local_named(name.clone(), SpawnOptions::default())
        .expect("spawn_local_named queues");

    // The register effect is queued for the scheduler drain.
    match rx.try_recv().expect("pushed") {
        HostOp::Register { name: n, pid: p } => {
            assert_eq!(n, name);
            assert_eq!(p.to_erly(), pid);
        }
        other => panic!("expected HostOp::Register, got {other:?}"),
    }

    // And whereis answers it from the push-only snapshot.
    assert_eq!(sub.whereis(&name), Some(pid));
    assert_eq!(sub.whereis(&atom("nonexistent")), None);
}

#[test]
fn register_then_unregister_updates_snapshot_and_channel() {
    let (mut sub, rx) = substrate();
    let name = atom("widget");
    let pid = test_pid(11);

    sub.register(name.clone(), pid.clone()).expect("register");
    let retained = sub
        .own_names
        .lock()
        .expect("own_names mutex poisoned")
        .get(&name)
        .cloned()
        .expect("registered name retains its pid");
    assert!(
        retained.local_parts(&sub.identity_domain).is_some(),
        "the private snapshot retains VM authority until the erly whereis boundary"
    );
    assert_eq!(sub.whereis(&name), Some(pid.clone()));
    assert!(matches!(
        rx.try_recv(),
        Ok(HostOp::Register {
            pid: registered,
            ..
        }) if registered == retained
    ));

    sub.unregister(name.clone()).expect("unregister");
    assert_eq!(sub.whereis(&name), None);
    assert!(matches!(rx.try_recv(), Ok(HostOp::Unregister { .. })));
}

#[test]
fn monitor_mints_ref_and_queues_bookkeeping() {
    let (mut sub, rx) = substrate();
    let from = test_pid(1);
    let target = test_pid(2);
    let ref_ = sub
        .monitor(from.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor");

    match rx.try_recv().expect("pushed") {
        HostOp::Monitor {
            from: f,
            target: HostMonitorTarget::Pid(t),
            ref_: r,
            deferred: false,
            ack: None,
        } => {
            assert_eq!(f.to_erly(), from);
            assert_eq!(t.to_erly(), target);
            assert_eq!(
                r.to_erly(),
                ref_,
                "the queued ref matches the one returned to the host"
            );
        }
        other => panic!("expected HostOp::Monitor, got {other:?}"),
    }
}

#[test]
fn link_flattens_target_to_pid() {
    let (mut sub, rx) = substrate();
    let from = test_pid(1);
    let to = test_pid(2);
    sub.link(from.clone(), LinkTarget::RemotePid(to.clone()))
        .expect("link");
    match rx.try_recv().expect("pushed") {
        HostOp::Link {
            from: f,
            to: t,
            deferred: false,
            ack: None,
        } => {
            assert_eq!(f.to_erly(), from);
            assert_eq!(t.to_erly(), to);
        }
        other => panic!("expected HostOp::Link, got {other:?}"),
    }
}

#[test]
fn terminate_local_drops_name_and_queues_teardown() {
    let (mut sub, rx) = substrate();
    let name = atom("ephemeral");
    let (pid, _mb) = sub
        .spawn_local_named(name.clone(), SpawnOptions::default())
        .expect("spawn");
    let _ = rx.try_recv(); // drain the Register

    sub.terminate_local(&pid);
    assert_eq!(sub.whereis(&name), None, "name dropped from snapshot");
    match rx.try_recv().expect("pushed") {
        HostOp::Resident { subject, op, .. } => match *op {
            ResidentHostOp::TerminateSelfSource { envelope } => {
                assert_eq!(subject.to_erly(), pid);
                assert!(envelope.into_source().is_normal());
            }
            other => panic!("expected resident normal teardown, got {other:?}"),
        },
        other => panic!("expected resident normal teardown, got {other:?}"),
    }
}

#[test]
fn closed_channel_surfaces_channel_closed_error() {
    let (mut sub, rx) = substrate();
    drop(rx); // the scheduler drain went away
    let err = sub
        .send(SendTarget::LocalPid(test_pid(1)), EtfTerm::Nil)
        .expect_err("a closed channel must fail loud, not silently drop");
    assert!(matches!(err, SubstrateError::ChannelClosed));
}

#[test]
fn delayed_host_start_preserves_its_pid_and_rejects_spawn_after_shutdown() {
    let identity_domain = VmIdentityDomain::new();
    let owner = VmIdentityRuntimeOwner::new(identity_domain.clone());
    let supervisor_pid = identity_domain
        .mint_pid(1, 0)
        .expect("active domain mints the resident supervisor pid");
    let (tx, _rx) = mpsc::channel();
    let host_op_tx = HostOpSender::without_wake_in_domain(tx, identity_domain.clone());

    drop(owner);
    let mut substrate =
        DreamSubstrateTx::with_self_pid(host_op_tx, Arc::new(PidGenerator::new()), supervisor_pid);
    let error = substrate
        .spawn_local(SpawnOptions::default())
        .expect_err("a delayed host task cannot mint a pid after VM shutdown");

    assert!(matches!(error, SubstrateError::ChannelClosed));
}

// ---------------------------------------------------------------------------
// read / alloc ops answer from snapshots (no channel traffic)
// ---------------------------------------------------------------------------

#[test]
fn local_pid_and_ref_are_unique_and_node_scoped() {
    let (mut sub, _rx) = substrate();
    let p1 = sub.local_pid();
    let p2 = sub.local_pid();
    assert_ne!(p1, p2, "successive local pids are unique");
    assert_eq!(p1.node().as_str(), NODE, "pid carries the node");

    let r1 = sub.local_ref();
    let r2 = sub.local_ref();
    assert_ne!(r1, r2, "successive local refs are unique");
    assert_eq!(r1.node().as_str(), NODE, "ref carries the node");
}

#[test]
fn is_local_pid_compares_node_and_creation() {
    let (sub, _rx) = substrate();
    assert!(sub.is_local_pid(&test_pid(1)), "same-node pid is local");
    let remote = ErlPid::new(atom("other@host"), 1, 0, 0);
    assert!(
        !sub.is_local_pid(&remote),
        "different-node pid is not local"
    );
    // Same node name but a different creation: a stale pid from a prior
    // incarnation. OTP keys node identity on `(sysname, creation)`, so this is
    // not local even though the node atom matches.
    let stale = ErlPid::new(atom(NODE), 1, 0, 1);
    assert!(
        !sub.is_local_pid(&stale),
        "same-node pid with a different creation is a prior incarnation, not local"
    );
}

#[test]
fn is_process_alive_reports_remote_as_live() {
    // The owning node is authoritative for a remote pid (global:where/1
    // contract): the substrate does not claim a remote process is dead.
    let (sub, _rx) = substrate();
    let remote = ErlPid::new(atom("other@host"), 1, 0, 0);
    assert!(sub.is_process_alive(&remote));
}

// ---------------------------------------------------------------------------
// HostOp value behavior
// ---------------------------------------------------------------------------

#[test]
fn rejected_effect_retains_its_move_only_source() {
    let (sub, rx) = substrate();
    drop(rx);
    let subject = sub.send_from();
    let source =
        SelectedHostSendSource::from_etf(&EtfTerm::Atom(atom("ok")), &sub.identity_domain).unwrap();
    let source = sub
        .tx
        .send_host_source(subject, SendDest::LocalName(atom("svc")), source)
        .expect_err("closed lane returns the original source");
    assert_eq!(wire(sub.materialize(source)), EtfTerm::Atom(atom("ok")));
}

#[test]
fn timer_refusal_preserves_identity_and_payload_error_precedence_without_publication() {
    use erly_node_substrate::TimerError;

    let domain = VmIdentityDomain::new();
    let lifetime = VmIdentityRuntimeOwner::new(domain.clone());
    let valid = domain.mint_pid(1, 0).unwrap().to_erly();
    let reference = domain.mint_ref([1, 0, 0]).unwrap().to_erly();
    let foreign = ErlPid::new(atom("peer@timer.test"), 1, 0, 1);
    let malformed = ErlPid::new(valid.node().clone(), 1 << 28, 0, valid.creation());
    let (tx, rx) = mpsc::channel();
    let sender = HostOpSender::without_wake_in_domain(tx, domain);
    let mut substrate = DreamSubstrateTx::new(sender, Arc::new(PidGenerator::new()));

    for invalid in [foreign, malformed] {
        assert!(matches!(
            substrate.start_timer(
                invalid.clone(),
                invalid.clone(),
                1,
                EtfTerm::Tuple(vec![]),
                true
            ),
            Err(TimerError::Substrate(SubstrateError::InvalidTimerOwner))
        ));
        assert!(matches!(
            substrate.start_timer(
                valid.clone(),
                invalid.clone(),
                1,
                EtfTerm::Tuple(vec![]),
                true
            ),
            Err(TimerError::Substrate(
                SubstrateError::InvalidTimerDestination
            ))
        ));
        assert!(matches!(
            substrate.cancel_timer(invalid, &reference),
            Err(TimerError::Substrate(SubstrateError::InvalidTimerOwner))
        ));
    }
    assert!(matches!(
        substrate.start_timer(
            valid.clone(),
            valid.clone(),
            1,
            EtfTerm::Tuple(vec![]),
            true
        ),
        Err(TimerError::Unsupported)
    ));
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));

    drop(lifetime);
    assert!(matches!(
        substrate.start_timer(
            valid.clone(),
            valid.clone(),
            1,
            EtfTerm::Tuple(vec![]),
            true
        ),
        Err(TimerError::Substrate(SubstrateError::InvalidTimerOwner))
    ));
    assert!(matches!(
        substrate.cancel_timer(valid, &reference),
        Err(TimerError::Substrate(SubstrateError::InvalidTimerOwner))
    ));
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn a_retired_resident_rejects_timer_effects_as_owner_gone() {
    use crate::{SubstrateTimerAck, SubstrateTimerOutcome};

    let (arm_ack, arm_reply) = SubstrateTimerAck::channel();
    ResidentHostOp::ArmSubstrateTimer {
        dest: dreamvm_term::Pid::external(test_pid(7)),
        after_ms: 1,
        msg: OwnedTerm::portable_nil(),
        wrapped: false,
        ack: arm_ack,
    }
    .reject_process_gone();
    assert_eq!(arm_reply.recv(), Ok(SubstrateTimerOutcome::OwnerGone));

    let (cancel_ack, cancel_reply) = SubstrateTimerAck::channel();
    ResidentHostOp::CancelSubstrateTimer {
        ref_: dreamvm_term::Ref::external(test_ref(1)),
        ack: cancel_ack,
    }
    .reject_process_gone();
    assert_eq!(cancel_reply.recv(), Ok(SubstrateTimerOutcome::OwnerGone));
}

#[test]
fn timer_calls_report_an_owner_gone_ack_as_a_closed_channel() {
    use crate::SubstrateTimerOutcome;
    use erly_node_substrate::TimerError;

    let (mut sub, rx) = substrate();
    let (owner, _mailbox) = sub
        .spawn_local(SpawnOptions::default())
        .expect("host spawns its self-pid");
    let reference = test_ref(1);

    // The scheduler completes each queued effect as owner-gone once the
    // resident's directory generation has retired.
    let retired = std::thread::spawn(move || {
        for _ in 0..2 {
            match rx.recv().expect("queued timer effect") {
                HostOp::CancelSubstrateTimer { ack, .. }
                | HostOp::ArmSubstrateTimer { ack, .. } => {
                    ack.complete(SubstrateTimerOutcome::OwnerGone)
                }
                other => panic!("expected a timer effect, got {other:?}"),
            }
        }
    });
    assert!(matches!(
        sub.cancel_timer(owner.clone(), &reference),
        Err(TimerError::Substrate(SubstrateError::ChannelClosed))
    ));
    assert!(matches!(
        sub.start_timer(owner.clone(), owner, 1, EtfTerm::Atom(atom("tick")), true),
        Err(TimerError::Substrate(SubstrateError::ChannelClosed))
    ));
    retired.join().expect("drain thread");
}

#[test]
fn typed_and_mref_send_destinations_preserve_classification_and_external_fallback() {
    let (mut sub, rx) = substrate();
    let local = test_pid(7);
    let stale = ErlPid::new(local.node().clone(), 7, 0, local.creation().wrapping_add(1));
    let malformed = ErlPid::new(local.node().clone(), 1 << 28, 0, local.creation());
    let cases = [
        (local, true),
        (remote_pid(7), false),
        (stale, false),
        (malformed, false),
    ];
    for (target, local) in cases {
        for operation in 0..3 {
            let reference = test_ref(42);
            let envelope = GenCallEnvelope {
                from_pid: target.clone(),
                tag: GenCallTag::Mref(reference.clone()),
                request: EtfTerm::Nil,
            };
            match operation {
                0 => sub.send_typed_pid(target.clone(), 7_u8).unwrap(),
                1 => sub.reply_gen_call_source_typed(&envelope, 7_u8).unwrap(),
                2 => sub
                    .reply_gen_call(&envelope, EtfTerm::SmallInteger(7))
                    .unwrap(),
                _ => unreachable!(),
            }
            let ObservedHostOp::Send { from, dest, msg } = sub.observe_send(rx.try_recv().unwrap())
            else {
                panic!("the original send source is published");
            };
            assert_eq!(from, sub.send_from());
            let pid = match dest {
                SendDest::LocalPid(pid) => {
                    assert!(local);
                    pid
                }
                SendDest::RemotePid(pid) => {
                    assert!(!local);
                    pid
                }
                other => panic!("unchanged PID destination, got {other:?}"),
            };
            assert_eq!(pid.to_erly(), target);
            assert_eq!(pid.local_parts(&sub.identity_domain).is_some(), local);
            let expected = if operation == 2 {
                EtfTerm::Tuple(vec![
                    EtfTerm::Reference(reference),
                    EtfTerm::SmallInteger(7),
                ])
            } else {
                EtfTerm::SmallInteger(7)
            };
            assert_eq!(wire(msg), expected);
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        }
    }
}

#[test]
fn typed_pid_send_and_mref_reply_return_the_original_source_when_ingress_is_closed() {
    let (mut sub, rx) = substrate();
    drop(rx);
    let target = test_pid(7);
    let reference = test_ref(42);
    let envelope = GenCallEnvelope {
        from_pid: target.clone(),
        tag: GenCallTag::Mref(reference),
        request: EtfTerm::Nil,
    };
    let send = sub.send_typed_pid(target, 17_u8).unwrap_err();
    assert_eq!(wire(sub.materialize(send)), EtfTerm::SmallInteger(17));
    let reply = sub
        .reply_gen_call_source_typed(&envelope, 19_u8)
        .unwrap_err();
    assert_eq!(wire(sub.materialize(reply)), EtfTerm::SmallInteger(19));
}

#[test]
fn cut1_boxed_variant_size_bounds() {
    let host_op_bytes = core::mem::size_of::<HostOp>();
    let query_bytes = core::mem::size_of::<crate::SubstrateQuery>();
    println!("HostOp={host_op_bytes} SubstrateQuery={query_bytes}");
    assert!(host_op_bytes <= 144);
    assert!(query_bytes <= 192);
}

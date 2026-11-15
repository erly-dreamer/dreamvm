//! Integration tests for the supervised pg host adapter.
//!
//! These drive the *real* host task (a spawned tokio task owning one real
//! `erly_pg_host_core::PgHost` per scope, each on its own resident DREAM
//! process and its own `DreamSubstrateTx`) through the asynchronous
//! [`PgHostHandle`] -- no mocking of the host. They verify:
//!
//! - a join via the handle is observable via `get_members` / `get_local_members`
//!   (the command-in / query bridge round-trips through the task);
//! - a `monitor_scope` subscriber sees a `{Ref, join, Group, Pids}` event drained
//!   from [`PgHostEvents`] when a member joins (the notification-out bridge);
//! - a `monitor` (single-group) subscriber sees only its own group's joins;
//! - `demonitor` stops further events;
//! - a non-local pid join surfaces the host error through the bridge;
//! - the peer connect/disconnect entry points are accepted by the bridge (the
//!   C3/C4 wiring seam) -- the cross-node remote-view sync semantics themselves
//!   are pinned by erly's own oracle in `erly-pg-host-core`;
//! - explicit host shutdown closes the command channel, after which surviving
//!   handles report `HostGone`.
//!
//! Member pids come from [`member_pid`], which admits a real resident in the
//! test VM: the host monitors what it is asked to join, so a pid the process
//! owner has never heard of is answered with an immediate `noproc` DOWN and
//! reaped on the spot.

use std::{
    future::Future,
    sync::{Arc, mpsc},
    thread::JoinHandle,
    time::Duration,
};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_node_substrate::{
    HostOp, HostOpSender, QuiescenceAck, QuiescenceWaitOutcome, SelectedHostSendSource,
    SelectedNativeExitSource, SendDest,
};
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::{
    NodeIdentityReservation, Pid as DreamPid, Ref as DreamRef, VmIdentityDomain,
    VmIdentityRuntimeOwner,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Runtime;

use crate::{HostEvent, HostRuntimeError, PgHostEvents, PgHostHandle};

const HOST_NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn group(s: &str) -> EtfTerm {
    EtfTerm::Atom(atom(s))
}

/// A local member pid backed by a real, resident process in this test's VM.
///
/// Resident rather than merely minted, and that distinction is the whole point
/// of this harness. Every scope now monitors its members from its own resident
/// pid, and DREAM answers a monitor on a pid its resident owner does not know
/// with an immediate `noproc` DOWN -- so a minted-but-never-spawned member would
/// be reaped the instant it joined. That is the exact defect the substrate move
/// fixes; a test must not reintroduce it by handing the host an identity with no
/// process behind it.
fn member_pid(vm: &PgTestVm) -> DreamPid {
    vm.member_pid()
}

fn local_ref(vm: &PgTestVm, ref_: &erly_symbols::Ref) -> DreamRef {
    vm.identity_domain()
        .classify_ref(ref_.clone(), None)
        .expect("the pg host returned a ref in the exact test identity")
}

/// The VM one test's host tasks live in: a real [`Scheduler`] owning a
/// real resident store, driven by a background pump thread, plus the one active
/// identity every host task here binds to.
///
/// # Why a scheduler at all
///
/// The pg host drives `DreamSubstrateTx`: scope creation is a
/// `SpawnChildRequest` round-trip, and member monitors, scope-name bindings and
/// notification deliveries are all [`HostOp`]s. With nothing draining those
/// these tests would *hang* on a reply rather than fail, and a hanging
/// preflight is far worse than a failing one. The pump is what keeps the
/// failure mode ordinary.
///
/// # Why the pump owns the scheduler on its own thread
///
/// These tests wait by blocking the *test* thread
/// (`rt.block_on(handle.join(..))`), so the test thread cannot also be the
/// thing calling `run_one`. That is the mirror image of
/// `tests/global_name_server_roundtrip.rs`, where the async side blocks and the
/// test thread pumps; the two-thread topology is the same, only the roles are
/// swapped.
///
/// Each test owns a fresh VM and identity domain. The global identity
/// reservation selects a distinct live node and creation pair when tests run
/// in parallel, while every pid and host inside one test still agrees on one
/// authority. Typed commands return only detached values, so the scheduler is
/// constructed, driven, observed, shut down, and dropped on its owner thread.
struct PgTestVm {
    /// The identity authority the scheduler mints from, and the
    /// domain every `spawn_in_domain` in this module is handed.
    identity_domain: VmIdentityDomain,
    /// Detached lanes into the same VM, cloned on the scheduler owner.
    wiring: crate::PgSchedulerWiring,
    /// Typed requests into the scheduler's fixed owner thread.
    commands: mpsc::Sender<PgTestCommand>,
    /// Joined on teardown so an asynchronous scheduler panic fails this test.
    owner: Option<JoinHandle<()>>,
}

enum PgTestCommand {
    AdmitMember(mpsc::SyncSender<DreamPid>),
    RegisteredPid {
        name: Atom,
        reply: mpsc::SyncSender<Option<DreamPid>>,
    },
    TakeDistSenders(mpsc::SyncSender<Vec<DreamPid>>),
    TakeMailboxMessage {
        pid: DreamPid,
        reply: mpsc::SyncSender<Option<EtfTerm>>,
    },
    InstallChannelAlias {
        alias: DreamRef,
        sender: dreamvm_process::CompletionSender,
        reply: mpsc::SyncSender<bool>,
    },
    Shutdown,
}

struct PgTestReady {
    identity_domain: VmIdentityDomain,
    wiring: crate::PgSchedulerWiring,
}

impl PgTestVm {
    fn start() -> Self {
        let (commands, command_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let owner = std::thread::Builder::new()
            .name("pg-test-scheduler-pump".to_owned())
            .spawn(move || run_pg_test_vm(ready_tx, command_rx))
            .expect("pg test scheduler owner thread spawns");

        let ready = match ready_rx.recv() {
            Ok(ready) => ready,
            Err(_) => match owner.join() {
                Ok(()) => panic!("pg test scheduler owner exited before startup"),
                Err(payload) => std::panic::resume_unwind(payload),
            },
        };
        Self {
            identity_domain: ready.identity_domain,
            wiring: ready.wiring,
            commands,
            owner: Some(owner),
        }
    }

    fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    fn wiring(&self) -> crate::PgSchedulerWiring {
        self.wiring.clone()
    }

    fn member_pid(&self) -> DreamPid {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(PgTestCommand::AdmitMember(reply))
            .expect("pg test scheduler owner accepts member admission");
        response
            .recv()
            .expect("pg test scheduler owner answers member admission")
    }

    fn registered_pid(&self, name: &Atom) -> Option<DreamPid> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(PgTestCommand::RegisteredPid {
                name: name.clone(),
                reply,
            })
            .expect("pg test scheduler owner accepts name lookup");
        response
            .recv()
            .expect("pg test scheduler owner answers name lookup")
    }

    fn take_dist_senders(&self) -> Vec<DreamPid> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(PgTestCommand::TakeDistSenders(reply))
            .expect("pg test scheduler owner accepts dist observation");
        response
            .recv()
            .expect("pg test scheduler owner answers dist observation")
    }

    fn take_mailbox_message(&self, pid: &DreamPid) -> Option<EtfTerm> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(PgTestCommand::TakeMailboxMessage {
                pid: pid.clone(),
                reply,
            })
            .expect("pg test scheduler owner accepts mailbox observation");
        response
            .recv()
            .expect("pg test scheduler owner answers mailbox observation")
    }

    fn install_channel_alias(
        &self,
        alias: DreamRef,
        sender: dreamvm_process::CompletionSender,
    ) -> bool {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(PgTestCommand::InstallChannelAlias {
                alias,
                sender,
                reply,
            })
            .expect("pg test scheduler owner accepts alias installation");
        response
            .recv()
            .expect("pg test scheduler owner answers alias installation")
    }

    fn kill_pid(&self, pid: &DreamPid) {
        self.wiring
            .host_op_tx
            .send_selected_native_exit_source(pid.clone(), SelectedNativeExitSource::normal())
            .expect("live test process accepts normal retirement");
        for _ in 0..200 {
            if !self
                .wiring
                .host_op_tx
                .has_live_pid_directory_entry(&pid.to_erly())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !self
                .wiring
                .host_op_tx
                .has_live_pid_directory_entry(&pid.to_erly()),
            "the killed process no longer has a live PID directory entry"
        );
    }
}

impl Drop for PgTestVm {
    fn drop(&mut self) {
        let already_panicking = std::thread::panicking();
        // Owner-control shutdown is not ordered after the host-effect lane.
        // Fence that lane first so an accepted ackless demonitor or cleanup
        // cannot be abandoned by an otherwise successful worker join.
        let fence_outcome = if already_panicking {
            None
        } else {
            let ack = QuiescenceAck::new();
            let sent = self
                .wiring
                .host_op_tx
                .send(HostOp::QuiescenceFence { ack: ack.clone() });
            Some(sent.map(|()| ack.wait_timeout(Duration::from_secs(5))))
        };

        let _ = self.commands.send(PgTestCommand::Shutdown);
        let joined = self.owner.take().map(JoinHandle::join);
        if already_panicking {
            return;
        }
        if let Some(Err(payload)) = joined {
            std::panic::resume_unwind(payload);
        }
        match fence_outcome {
            Some(Ok(QuiescenceWaitOutcome::Applied)) => {}
            Some(Ok(outcome)) => {
                panic!("pg test scheduler quiescence fence failed: {outcome:?}")
            }
            Some(Err(error)) => panic!("pg test scheduler quiescence fence failed: {error}"),
            None => unreachable!("normal teardown always records a quiescence outcome"),
        }
    }
}

fn run_pg_test_vm(ready: mpsc::SyncSender<PgTestReady>, commands: mpsc::Receiver<PgTestCommand>) {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let identity_domain = scheduler.vm_identity_domain().clone();
    let token = identity_domain
        .begin_distribution_incarnation()
        .expect("reserve test identity incarnation");
    let mut identity =
        NodeIdentityReservation::select(NodeName::parse(HOST_NODE).expect("valid test node"), 37);
    identity_domain
        .activate_distribution(&token, &mut identity)
        .expect("activate test identity");

    // The first run entry fixes the Store home before any detached handle is
    // published to the test thread.
    let _ = scheduler.run_one();
    ready
        .send(PgTestReady {
            identity_domain,
            wiring: crate::PgSchedulerWiring::from_scheduler(&scheduler),
        })
        .expect("pg test harness receives scheduler readiness");

    'owner: loop {
        loop {
            match commands.try_recv() {
                Ok(command) => {
                    if serve_pg_test_command(command, &mut scheduler) {
                        break 'owner;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break 'owner,
            }
        }

        if matches!(scheduler.run_one(), RunResult::Drained) {
            match commands.recv_timeout(Duration::from_millis(1)) {
                Ok(command) => {
                    if serve_pg_test_command(command, &mut scheduler) {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
}

fn serve_pg_test_command(command: PgTestCommand, scheduler: &mut Scheduler) -> bool {
    match command {
        PgTestCommand::AdmitMember(reply) => {
            let _ = reply.send(scheduler.test_admit_resident(SpawnOpts::default()));
            false
        }
        PgTestCommand::RegisteredPid { name, reply } => {
            let index = scheduler
                .arc_atom_table()
                .intern(name.as_str())
                .expect("intern a pg test name");
            let found = match scheduler.process_services().whereis_name(&index) {
                Some(dreamvm_process::RegName::Pid(pid)) => Some(pid),
                Some(other) => panic!("pg test name resolved to a non-process owner: {other:?}"),
                None => None,
            };
            let _ = reply.send(found);
            false
        }
        PgTestCommand::TakeDistSenders(reply) => {
            let senders = scheduler
                .dist_outbox()
                .take_sends()
                .into_iter()
                .map(|send| send.into_parts().1)
                .collect();
            let _ = reply.send(senders);
            false
        }
        PgTestCommand::TakeMailboxMessage { pid, reply } => {
            let message = scheduler
                .test_take_mailbox_message(&pid)
                .expect("pg test scheduler reads resident mailbox")
                .map(|message| {
                    dreamvm_etf::owned_to_etf(message)
                        .expect("pg test mailbox message is representable as ETF")
                });
            let _ = reply.send(message);
            false
        }
        PgTestCommand::InstallChannelAlias {
            alias,
            sender,
            reply,
        } => {
            let _ = reply.send(scheduler.test_insert_channel_alias(alias, sender));
            false
        }
        PgTestCommand::Shutdown => true,
    }
}

/// A multi-thread runtime for the real async host task and the test's explicit
/// top-level waits on its query futures.
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

fn spawn_host(vm: &PgTestVm, rt: &Runtime) -> (PgHostHandle, PgHostEvents) {
    let (handle, events) = PgHostHandle::spawn_in_domain(
        vm.identity_domain().clone(),
        atom("pg"),
        vm.wiring(),
        rt.handle().clone(),
    )
    .expect("host task spawns");
    (handle, events)
}

fn send_group_subscription(
    vm: &PgTestVm,
    transport_from: &DreamPid,
    subscriber: &DreamPid,
    group: EtfTerm,
    reference_id: u32,
) -> ErlRef {
    let call_ref = vm
        .identity_domain()
        .mint_ref([reference_id, 0, 0])
        .expect("test call reference belongs to the active identity")
        .to_erly();
    send_group_subscription_with_tag(
        vm,
        transport_from,
        subscriber,
        group,
        EtfTerm::Reference(call_ref.clone()),
    );
    call_ref
}

fn send_group_subscription_with_tag(
    vm: &PgTestVm,
    transport_from: &DreamPid,
    subscriber: &DreamPid,
    group: EtfTerm,
    reply_tag: EtfTerm,
) {
    let request = EtfTerm::Tuple(vec![
        EtfTerm::Atom(atom("subscribe")),
        EtfTerm::Tuple(vec![EtfTerm::Atom(atom("group")), group]),
    ]);
    send_managed_gen_call_with_tag(vm, transport_from, subscriber, request, reply_tag);
}

fn send_scope_subscription(
    vm: &PgTestVm,
    transport_from: &DreamPid,
    subscriber: &DreamPid,
    reference_id: u32,
) -> ErlRef {
    let call_ref = vm
        .identity_domain()
        .mint_ref([reference_id, 0, 0])
        .expect("test call reference belongs to the active identity")
        .to_erly();
    let request = EtfTerm::Tuple(vec![
        EtfTerm::Atom(atom("subscribe")),
        EtfTerm::Atom(atom("scope")),
    ]);
    send_managed_gen_call_with_tag(
        vm,
        transport_from,
        subscriber,
        request,
        EtfTerm::Reference(call_ref.clone()),
    );
    call_ref
}

fn send_unsubscribe(
    vm: &PgTestVm,
    transport_from: &DreamPid,
    subscriber: &DreamPid,
    subscription_ref: EtfTerm,
    reference_id: u32,
) -> ErlRef {
    let call_ref = vm
        .identity_domain()
        .mint_ref([reference_id, 0, 0])
        .expect("test call reference belongs to the active identity")
        .to_erly();
    let request = EtfTerm::Tuple(vec![EtfTerm::Atom(atom("unsubscribe")), subscription_ref]);
    send_managed_gen_call_with_tag(
        vm,
        transport_from,
        subscriber,
        request,
        EtfTerm::Reference(call_ref.clone()),
    );
    call_ref
}

fn send_managed_gen_call_with_tag(
    vm: &PgTestVm,
    transport_from: &DreamPid,
    subscriber: &DreamPid,
    request: EtfTerm,
    reply_tag: EtfTerm,
) {
    let envelope = EtfTerm::Tuple(vec![
        EtfTerm::Atom(atom("$gen_call")),
        EtfTerm::Tuple(vec![EtfTerm::Pid(subscriber.to_erly()), reply_tag]),
        request,
    ]);
    let source = SelectedHostSendSource::from_etf(&envelope, vm.identity_domain())
        .expect("test subscription envelope is a valid selected send source");
    vm.wiring
        .host_op_tx
        .send(HostOp::OffVmSendSource {
            from: transport_from.clone(),
            dest: SendDest::LocalName(atom("pg")),
            source,
        })
        .expect("scheduler accepts the raw pg subscription send");
}

fn await_mailbox_message(vm: &PgTestVm, pid: &DreamPid) -> EtfTerm {
    for _ in 0..200 {
        if let Some(message) = vm.take_mailbox_message(pid) {
            return message;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("resident mailbox did not receive the expected subscription reply");
}

/// The module's scheduler pump really drains [`HostOp`]s queued from another
/// thread.
///
/// This is the one property the rest of the module depends on without
/// asserting, and the reason [`PgTestVm`] exists at all: `HostOpSender::send`
/// only *queues*, so before this harness had a scheduler a queued op sat unread
/// forever and the tests passed anyway. Once scope creation is a real
/// `SpawnChildRequest` round-trip that silence becomes a hang, so the drain is
/// worth pinning directly rather than inferring from a pg test that happens to
/// pass. `Register` is the cheapest op with an authoritative, observable effect
/// (the scheduler's registered-name operation).
#[test]
fn the_scheduler_pump_drains_queued_host_ops() {
    const PROBE: &str = "pg_test_pump_probe";

    let vm = PgTestVm::start();
    let pid = member_pid(&vm);
    let name = atom(PROBE);

    vm.wiring
        .host_op_tx
        .send(HostOp::Register {
            name: name.clone(),
            pid: pid.clone(),
        })
        .expect("the pumped scheduler still owns its host-op receiver");

    for _ in 0..200 {
        if let Some(found) = vm.registered_pid(&name) {
            assert_eq!(found, pid, "the name resolves to the pid the op named");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the pump never drained the queued HostOp::Register");
}

#[test]
fn host_requires_an_active_identity_incarnation() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let dormant = VmIdentityDomain::new();
    let Err(error) =
        PgHostHandle::spawn_in_domain(dormant, atom("pg"), vm.wiring(), rt.handle().clone())
    else {
        panic!("a dormant domain cannot own a pg host");
    };
    assert!(matches!(error, HostRuntimeError::IdentityDormant));

    // An exact dynamic-name reservation can represent an invalid peer proposal
    // with creation zero. Even though the lifecycle is Distributed, pg must
    // never bind its internal pids and monitors to the boot sentinel.
    let zero_creation = VmIdentityDomain::new();
    let token = zero_creation
        .begin_distribution_incarnation()
        .expect("reserve zero-creation regression identity");
    let mut reservation = NodeIdentityReservation::exact(
        NodeName::parse("pg-zero@127.0.0.1").expect("valid test node"),
        0,
    )
    .expect("reserve the otherwise collision-free exact pair");
    zero_creation
        .activate_distribution(&token, &mut reservation)
        .expect("activate the exact zero-creation regression identity");
    let Err(error) =
        PgHostHandle::spawn_in_domain(zero_creation, atom("pg"), vm.wiring(), rt.handle().clone())
    else {
        panic!("a zero-creation identity cannot own a pg host");
    };
    assert!(matches!(error, HostRuntimeError::IdentityDormant));

    let terminal = VmIdentityDomain::new();
    drop(VmIdentityRuntimeOwner::new(terminal.clone()));
    let Err(error) =
        PgHostHandle::spawn_in_domain(terminal, atom("pg"), vm.wiring(), rt.handle().clone())
    else {
        panic!("a terminal domain cannot own a pg host");
    };
    assert!(matches!(error, HostRuntimeError::IdentityTerminal));
}

#[test]
fn host_uses_the_domain_exact_non_default_creation() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);
    let identity = handle.identity_domain().wire_identity();
    assert_ne!(identity.creation(), 1);

    let member = member_pid(&vm);
    rt.block_on(handle.join(group("exact-incarnation"), vec![member.clone()]))
        .expect("the host accepts a member from the exact bound incarnation");
    assert_eq!(
        rt.block_on(handle.get_members(group("exact-incarnation")))
            .unwrap(),
        vec![member.to_erly()]
    );
    handle.shutdown();
}

/// Poll the event receiver until it yields at least one event or `tries`
/// short sleeps elapse. The notification crosses an async task boundary, so a
/// bounded retry loop is the deterministic way to observe it from a sync test.
fn await_events(events: &PgHostEvents, tries: usize) -> Vec<HostEvent> {
    for _ in 0..tries {
        let drained = events.drain();
        if !drained.is_empty() {
            return drained;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    events.drain()
}

/// Poll the event receiver until at least `want` events have ACCUMULATED, or
/// `tries` short sleeps elapse. Returns everything drained so far.
///
/// `await_events` returns the moment ANY event arrives -- correct when exactly
/// one event is expected, but a flake source when several are expected and they
/// arrive across separate async-task service cycles (the first drain captures
/// one, the rest are still in flight). Under the full-workspace parallel test
/// load that staggering widens, so a caller asserting on `len() == N` can
/// observe `N-1`. This helper waits for the full count before returning while
/// staying intent-preserving: if the events genuinely never arrive, the budget
/// expires and the caller's `len() == N` assertion still fails on the short
/// count -- only the transient staggering is tolerated, not a real miss.
fn await_n_events(events: &PgHostEvents, want: usize, tries: usize) -> Vec<HostEvent> {
    let mut acc = Vec::new();
    for _ in 0..tries {
        acc.extend(events.drain());
        if acc.len() >= want {
            return acc;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    acc.extend(events.drain());
    acc
}

/// Decode a `{Ref, join|leave, Group, [Pid...]}` notification into its parts.
fn decode(term: &EtfTerm) -> (String, EtfTerm, Vec<ErlPid>) {
    let EtfTerm::Tuple(elems) = term else {
        panic!("expected 4-tuple notification, got {term:?}");
    };
    assert_eq!(elems.len(), 4, "notification must be a 4-tuple: {elems:?}");
    let action = match &elems[1] {
        EtfTerm::Atom(a) => a.as_str().to_string(),
        other => panic!("element 1 must be an atom, got {other:?}"),
    };
    let g = elems[2].clone();
    let pids = match &elems[3] {
        EtfTerm::Nil => vec![],
        EtfTerm::List { elements, tail } => {
            assert_eq!(**tail, EtfTerm::Nil, "pid list must be proper");
            elements
                .iter()
                .map(|e| match e {
                    EtfTerm::Pid(p) => p.clone(),
                    other => panic!("pid list element must be a pid, got {other:?}"),
                })
                .collect()
        }
        other => panic!("element 3 must be a list, got {other:?}"),
    };
    (action, g, pids)
}

// ---------------------------------------------------------------------------
// Command-in / query bridge
// ---------------------------------------------------------------------------

#[test]
fn join_is_observable_via_get_members() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);

    let pid = member_pid(&vm);
    rt.block_on(handle.join(group("workers"), vec![pid.clone()]))
        .expect("join ok");

    assert_eq!(
        rt.block_on(handle.get_members(group("workers"))).unwrap(),
        vec![pid.to_erly()]
    );
    assert_eq!(
        rt.block_on(handle.get_local_members(group("workers")))
            .unwrap(),
        vec![pid.to_erly()]
    );
    assert_eq!(
        rt.block_on(handle.which_groups()).unwrap(),
        vec![group("workers")]
    );

    handle.shutdown();
}

/// Two scopes on one host are completely independent registries: a group joined
/// in scope `s1` is invisible in scope `s2`, and a leave in `s1` does not touch
/// `s2`. This is OTP `pg`'s multi-scope contract -- a scope "is used to register
/// [the scope `gen_server`] locally, and to name an ETS table" (`pg.erl:96-105`),
/// so `pg:join(s1, G, P)` and `pg:join(s2, G, P)` are separate registries
/// (`pg.erl:236-238`). Before per-scope isolation, both `s1` and `s2` collapsed
/// onto the single host registry and this test would have seen `s2` contain the
/// `s1` member.
#[test]
fn scopes_are_independent_registries() {
    let vm = PgTestVm::start();
    let rt = runtime();
    // The host's default scope is `pg`; `s1` and `s2` are two further,
    // independent scopes created on first use inside the host task.
    let (handle, _events) = spawn_host(&vm, &rt);
    let s1 = atom("s1");
    let s2 = atom("s2");

    let p1 = member_pid(&vm);
    let p2 = member_pid(&vm);

    // Join the same group key `G` in BOTH scopes, with a different member each.
    rt.block_on(handle.join_in(s1.clone(), group("g"), vec![p1.clone()]))
        .expect("join in s1");
    rt.block_on(handle.join_in(s2.clone(), group("g"), vec![p2.clone()]))
        .expect("join in s2");

    // Each scope sees ONLY its own member -- the registries do not bleed.
    assert_eq!(
        rt.block_on(handle.get_members_in(s1.clone(), group("g")))
            .unwrap(),
        vec![p1.to_erly()],
        "s1's group g holds only p1"
    );
    assert_eq!(
        rt.block_on(handle.get_members_in(s2.clone(), group("g")))
            .unwrap(),
        vec![p2.to_erly()],
        "s2's group g holds only p2"
    );

    // The default `pg` scope was never joined, so it is empty -- proving the
    // default scope is its own registry too, distinct from s1/s2.
    assert!(
        rt.block_on(handle.get_members(group("g")))
            .unwrap()
            .is_empty(),
        "the default pg scope is untouched by s1/s2 joins"
    );

    // which_groups is per-scope: group `g` exists in s1 and s2 but not pg.
    assert_eq!(
        rt.block_on(handle.which_groups_in(s1.clone())).unwrap(),
        vec![group("g")]
    );
    assert_eq!(
        rt.block_on(handle.which_groups_in(s2.clone())).unwrap(),
        vec![group("g")]
    );
    assert!(rt.block_on(handle.which_groups()).unwrap().is_empty());

    // Leaving in s1 must NOT affect s2: the isolation holds for removals too.
    assert!(
        rt.block_on(handle.leave_in(s1.clone(), group("g"), vec![p1]))
            .expect("leave in s1"),
        "leave removed p1 from s1"
    );
    assert!(
        rt.block_on(handle.get_members_in(s1, group("g")))
            .unwrap()
            .is_empty(),
        "s1's group g is now empty"
    );
    assert_eq!(
        rt.block_on(handle.get_members_in(s2, group("g"))).unwrap(),
        vec![p2.to_erly()],
        "s2 is unaffected by the leave in s1"
    );

    handle.shutdown();
}

#[test]
fn leave_removes_the_member() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);

    let pid = member_pid(&vm);
    rt.block_on(handle.join(group("workers"), vec![pid.clone()]))
        .expect("join");
    assert!(
        rt.block_on(handle.leave(group("workers"), vec![pid]))
            .expect("leave"),
        "leave removed the member"
    );

    assert!(
        rt.block_on(handle.get_members(group("workers")))
            .unwrap()
            .is_empty()
    );
    assert!(rt.block_on(handle.which_groups()).unwrap().is_empty());

    handle.shutdown();
}

#[test]
fn join_of_non_local_pid_surfaces_typed_pid_not_local() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);

    // A pid on a different node: PgHost::join rejects it (PidNotLocal). The
    // error must cross the bridge as the typed HostRuntimeError::PidNotLocal
    // carrying the offending pid, so the pg BIF can build OTP's
    // error:{nolocal, Pid} reason without string-matching.
    let foreign = ErlPid::new(atom("other@127.0.0.1"), 7, 0, 1);
    let err = rt
        .block_on(handle.join(group("workers"), vec![DreamPid::external(foreign.clone())]))
        .unwrap_err();
    assert!(
        matches!(&err, HostRuntimeError::PidNotLocal { pid } if *pid == foreign),
        "expected PidNotLocal carrying the offending pid, got {err:?}"
    );

    handle.shutdown();
}

// ---------------------------------------------------------------------------
// Notification-out bridge (monitor_scope / monitor / demonitor)
// ---------------------------------------------------------------------------

#[test]
fn monitor_scope_subscriber_receives_join_notification() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, events) = spawn_host(&vm, &rt);

    let subscriber = member_pid(&vm);
    let (ref_, snapshot) = rt
        .block_on(handle.monitor_scope(subscriber.to_erly()))
        .expect("monitor_scope");
    assert!(snapshot.is_empty(), "fresh scope snapshot is empty");

    let member = member_pid(&vm);
    rt.block_on(handle.join(group("workers"), vec![member.clone()]))
        .expect("join");

    let drained = await_events(&events, 50);
    assert_eq!(drained.len(), 1, "exactly one notification: {drained:?}");
    let event = &drained[0];
    assert_eq!(
        event.subscriber,
        subscriber.to_erly(),
        "routed to the DREAM subscriber"
    );
    let (action, g, pids) = decode(&event.notification);
    assert_eq!(action, "join");
    assert_eq!(g, group("workers"));
    assert_eq!(pids, vec![member.to_erly()]);
    // The notification's Ref matches the subscription's.
    let EtfTerm::Tuple(elems) = &event.notification else {
        unreachable!()
    };
    assert_eq!(elems[0], EtfTerm::Reference(ref_));

    handle.shutdown();
}

#[test]
fn monitor_group_only_sees_its_own_group() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, events) = spawn_host(&vm, &rt);

    let subscriber = member_pid(&vm);
    let (_ref, members) = rt
        .block_on(handle.monitor(group("alpha"), subscriber.to_erly()))
        .expect("monitor");
    assert!(members.is_empty());

    // A join on a DIFFERENT group must not notify this group subscriber.
    rt.block_on(handle.join(group("beta"), vec![member_pid(&vm)]))
        .expect("join beta");
    assert!(
        await_events(&events, 5).is_empty(),
        "group subscriber must not see other-group joins"
    );

    // A join on the watched group DOES notify.
    let watched = member_pid(&vm);
    rt.block_on(handle.join(group("alpha"), vec![watched.clone()]))
        .expect("join alpha");
    let drained = await_events(&events, 50);
    assert_eq!(drained.len(), 1);
    let (action, g, pids) = decode(&drained[0].notification);
    assert_eq!(action, "join");
    assert_eq!(g, group("alpha"));
    assert_eq!(pids, vec![watched.to_erly()]);

    handle.shutdown();
}

#[test]
fn raw_group_subscription_replies_routes_updates_and_rejects_retired_from() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, events) = spawn_host(&vm, &rt);

    let subscriber = member_pid(&vm);
    let existing = member_pid(&vm);
    rt.block_on(handle.join(group("raw_group"), vec![existing.clone()]))
        .expect("seed the subscription snapshot");

    assert!(
        vm.wiring
            .host_op_tx
            .has_live_pid_directory_entry(&subscriber.to_erly())
    );
    let call_ref = send_group_subscription(&vm, &subscriber, &subscriber, group("raw_group"), 101);
    let reply = await_mailbox_message(&vm, &subscriber);
    let EtfTerm::Tuple(reply) = &reply else {
        panic!("gen-call reply is a tuple: {reply:?}");
    };
    assert_eq!(reply.len(), 2);
    assert_eq!(reply[0], EtfTerm::Reference(call_ref));
    let EtfTerm::Tuple(snapshot) = &reply[1] else {
        panic!(
            "subscription result contains ref and snapshot: {:?}",
            reply[1]
        );
    };
    assert_eq!(snapshot.len(), 2);
    let EtfTerm::Reference(subscription_ref) = &snapshot[0] else {
        panic!("subscription result starts with its ref: {:?}", snapshot[0]);
    };
    let EtfTerm::List { elements, tail } = &snapshot[1] else {
        panic!("group snapshot is a proper list: {:?}", snapshot[1]);
    };
    assert_eq!(elements, &vec![EtfTerm::Pid(existing.to_erly())]);
    assert_eq!(tail.as_ref(), &EtfTerm::Nil);

    let joined = member_pid(&vm);
    rt.block_on(handle.join(group("raw_group"), vec![joined.clone()]))
        .expect("join after group subscription");
    rt.block_on(handle.leave(group("raw_group"), vec![joined.clone()]))
        .expect("leave after group subscription");
    let notifications = await_events(&events, 50);
    assert_eq!(notifications.len(), 2, "join and leave are both routed");
    let (action, joined_group, pids) = decode(&notifications[0].notification);
    assert_eq!(action, "join");
    assert_eq!(joined_group, group("raw_group"));
    assert_eq!(pids, vec![joined.to_erly()]);
    let (action, left_group, pids) = decode(&notifications[1].notification);
    assert_eq!(action, "leave");
    assert_eq!(left_group, group("raw_group"));
    assert_eq!(pids, vec![joined.to_erly()]);
    assert_eq!(notifications[0].subscriber, subscriber.to_erly());
    assert_eq!(notifications[1].subscriber, subscriber.to_erly());
    assert!(matches!(
        &notifications[0].notification,
        EtfTerm::Tuple(parts) if parts.first() == Some(&EtfTerm::Reference(subscription_ref.clone()))
    ));

    vm.kill_pid(&subscriber);
    rt.block_on(handle.get_members(group("raw_group")))
        .expect("get_members acknowledges the earlier owner-exit cleanup");

    // A live channel alias keeps the stale caller's refusal observable after
    // its pid has left the directory.
    let transport = member_pid(&vm);
    let alias = vm
        .identity_domain()
        .mint_ref([104, 0, 0])
        .expect("test reply alias belongs to the active identity");
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    assert!(vm.install_channel_alias(
        alias.clone(),
        dreamvm_process::CompletionSender::new_owned(move |term| {
            let reply = dreamvm_etf::owned_to_etf(term)
                .expect("managed subscription response is representable as ETF");
            let _ = reply_tx.send(reply);
        }),
    ));
    let alias_tag = EtfTerm::List {
        elements: vec![EtfTerm::Atom(atom("alias"))],
        tail: Box::new(EtfTerm::Reference(alias.to_erly())),
    };
    send_group_subscription_with_tag(
        &vm,
        &transport,
        &subscriber,
        group("retired_group"),
        alias_tag.clone(),
    );
    let stale_reply = reply_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("stale local caller receives a managed refusal through its alias");
    assert_eq!(
        stale_reply,
        EtfTerm::Tuple(vec![
            alias_tag,
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("error")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(atom("pg_error")),
                    EtfTerm::Atom(atom("host")),
                ]),
            ]),
        ])
    );

    let marker_subscriber = member_pid(&vm);
    let marker_call_ref = send_group_subscription(
        &vm,
        &marker_subscriber,
        &marker_subscriber,
        group("marker_group"),
        105,
    );
    let marker_reply = await_mailbox_message(&vm, &marker_subscriber);
    let EtfTerm::Tuple(marker_reply) = &marker_reply else {
        panic!("live marker subscription reply is a tuple: {marker_reply:?}");
    };
    assert_eq!(marker_reply.len(), 2);
    assert_eq!(marker_reply[0], EtfTerm::Reference(marker_call_ref));
    let EtfTerm::Tuple(marker_snapshot) = &marker_reply[1] else {
        panic!("live marker snapshot is a tuple: {:?}", marker_reply[1]);
    };
    assert_eq!(marker_snapshot.len(), 2);
    assert!(matches!(&marker_snapshot[0], EtfTerm::Reference(_)));
    assert_eq!(
        marker_snapshot[1],
        EtfTerm::Nil,
        "empty group snapshot is encoded as the canonical nil term"
    );

    rt.block_on(handle.join(group("retired_group"), vec![member_pid(&vm)]))
        .expect("join after the stale subscription was refused");
    let marker_member = member_pid(&vm);
    rt.block_on(handle.join(group("marker_group"), vec![marker_member.clone()]))
        .expect("live marker receives a later ordered notification");

    let mut after_refusal = Vec::new();
    for _ in 0..50 {
        after_refusal.extend(events.drain());
        if after_refusal.iter().any(|event| {
            let (action, notified_group, pids) = decode(&event.notification);
            action == "join"
                && notified_group == group("marker_group")
                && pids == vec![marker_member.to_erly()]
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        after_refusal.len(),
        1,
        "only the live marker notification arrives after the stale refusal"
    );
    let (action, notified_group, pids) = decode(&after_refusal[0].notification);
    assert_eq!(action, "join");
    assert_eq!(notified_group, group("marker_group"));
    assert_eq!(pids, vec![marker_member.to_erly()]);
    assert_eq!(after_refusal[0].subscriber, marker_subscriber.to_erly());

    handle.shutdown();
}

#[test]
fn managed_scope_gen_call_subscribe_scope_and_unsubscribe() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, events) = spawn_host(&vm, &rt);

    let existing = member_pid(&vm);
    rt.block_on(handle.join(group("scope_grp"), vec![existing.clone()]))
        .expect("seed scope snapshot");

    let subscriber = member_pid(&vm);
    let call_ref = send_scope_subscription(&vm, &subscriber, &subscriber, 210);
    let reply = await_mailbox_message(&vm, &subscriber);
    let EtfTerm::Tuple(reply) = &reply else {
        panic!("gen-call reply is a tuple: {reply:?}");
    };
    assert_eq!(reply.len(), 2);
    assert_eq!(reply[0], EtfTerm::Reference(call_ref));

    let EtfTerm::Tuple(sub_result) = &reply[1] else {
        panic!("subscription result is a tuple: {:?}", reply[1]);
    };
    assert_eq!(sub_result.len(), 2);
    let EtfTerm::Reference(subscription_ref) = &sub_result[0] else {
        panic!(
            "subscription result starts with its ref: {:?}",
            sub_result[0]
        );
    };
    let EtfTerm::Map(map_entries) = &sub_result[1] else {
        panic!("scope snapshot is a map: {:?}", sub_result[1]);
    };
    assert_eq!(map_entries.len(), 1);
    assert_eq!(map_entries[0].0, group("scope_grp"));
    assert_eq!(
        map_entries[0].1,
        EtfTerm::List {
            elements: vec![EtfTerm::Pid(existing.to_erly())],
            tail: Box::new(EtfTerm::Nil),
        }
    );

    let new_member = member_pid(&vm);
    rt.block_on(handle.join(group("scope_grp"), vec![new_member.clone()]))
        .expect("join after scope subscription");
    let notifications = await_events(&events, 50);
    assert_eq!(notifications.len(), 1);
    let (action, joined_group, pids) = decode(&notifications[0].notification);
    assert_eq!(action, "join");
    assert_eq!(joined_group, group("scope_grp"));
    assert_eq!(pids, vec![new_member.to_erly()]);
    assert_eq!(notifications[0].subscriber, subscriber.to_erly());

    // Unsubscribe with valid ref
    let unsub_ref = send_unsubscribe(
        &vm,
        &subscriber,
        &subscriber,
        EtfTerm::Reference(subscription_ref.clone()),
        211,
    );
    let unsub_reply = await_mailbox_message(&vm, &subscriber);
    assert_eq!(
        unsub_reply,
        EtfTerm::Tuple(vec![
            EtfTerm::Reference(unsub_ref),
            EtfTerm::Atom(atom("ok")),
        ])
    );

    // After unsubscribe, further joins generate no notifications
    let another_member = member_pid(&vm);
    rt.block_on(handle.join(group("scope_grp"), vec![another_member.clone()]))
        .expect("join after unsubscribe");
    assert!(
        await_events(&events, 5).is_empty(),
        "no events after unsubscribe"
    );

    // Unsubscribe with an unknown ref still replies ok (OTP 29 idempotent behavior)
    let unknown_sub_ref = vm
        .identity_domain()
        .mint_ref([299, 0, 0])
        .expect("mint unknown ref")
        .to_erly();
    let unsub_unknown_ref = send_unsubscribe(
        &vm,
        &subscriber,
        &subscriber,
        EtfTerm::Reference(unknown_sub_ref),
        212,
    );
    let unsub_unknown_reply = await_mailbox_message(&vm, &subscriber);
    assert_eq!(
        unsub_unknown_reply,
        EtfTerm::Tuple(vec![
            EtfTerm::Reference(unsub_unknown_ref),
            EtfTerm::Atom(atom("ok")),
        ])
    );

    handle.shutdown();
}

#[test]
fn managed_scope_gen_call_subscriber_down_removes_subscription() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, events) = spawn_host(&vm, &rt);
    rt.block_on(handle.which_groups())
        .expect("start default pg scope");

    let subscriber = member_pid(&vm);
    let call_ref = send_scope_subscription(&vm, &subscriber, &subscriber, 220);
    let reply = await_mailbox_message(&vm, &subscriber);
    let EtfTerm::Tuple(reply) = &reply else {
        panic!("gen-call reply is a tuple: {reply:?}");
    };
    assert_eq!(reply[0], EtfTerm::Reference(call_ref));

    // Kill the subscriber process; the scheduler delivers DOWN to the scope actor,
    // which automatically removes the subscription from erly_pg_host_core::PgHost.
    vm.kill_pid(&subscriber);

    // A later join should not route any events to the dead subscriber
    let member = member_pid(&vm);
    rt.block_on(handle.join(group("scope_down_grp"), vec![member.clone()]))
        .expect("join after subscriber killed");
    assert!(
        await_events(&events, 5).is_empty(),
        "dead subscriber must not receive notifications"
    );

    handle.shutdown();
}

#[test]
fn managed_scope_gen_call_rejects_foreign_or_dead_subscriber_and_invalid_forms() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);
    rt.block_on(handle.which_groups())
        .expect("start default pg scope");

    // 1. Foreign subscriber receives managed refusal via alias
    let transport = member_pid(&vm);
    let alias1 = vm
        .identity_domain()
        .mint_ref([301, 0, 0])
        .expect("mint ref");
    let (reply_tx1, reply_rx1) = mpsc::sync_channel(1);
    assert!(vm.install_channel_alias(
        alias1.clone(),
        dreamvm_process::CompletionSender::new_owned(move |term| {
            let reply = dreamvm_etf::owned_to_etf(term).expect("owned to etf");
            let _ = reply_tx1.send(reply);
        }),
    ));
    let alias_tag1 = EtfTerm::List {
        elements: vec![EtfTerm::Atom(atom("alias"))],
        tail: Box::new(EtfTerm::Reference(alias1.to_erly())),
    };
    let foreign = DreamPid::external(ErlPid::new(atom("other@127.0.0.1"), 7, 0, 1));
    let req1 = EtfTerm::Tuple(vec![
        EtfTerm::Atom(atom("subscribe")),
        EtfTerm::Atom(atom("scope")),
    ]);
    send_managed_gen_call_with_tag(&vm, &transport, &foreign, req1, alias_tag1.clone());
    let foreign_reply = reply_rx1
        .recv_timeout(Duration::from_secs(1))
        .expect("foreign subscriber refusal");
    assert_eq!(
        foreign_reply,
        EtfTerm::Tuple(vec![
            alias_tag1,
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("error")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(atom("pg_error")),
                    EtfTerm::Atom(atom("host")),
                ]),
            ]),
        ])
    );

    // 2. Dead subscriber receives managed refusal via alias
    let dead_sub = member_pid(&vm);
    vm.kill_pid(&dead_sub);
    let alias2 = vm
        .identity_domain()
        .mint_ref([302, 0, 0])
        .expect("mint ref");
    let (reply_tx2, reply_rx2) = mpsc::sync_channel(1);
    assert!(vm.install_channel_alias(
        alias2.clone(),
        dreamvm_process::CompletionSender::new_owned(move |term| {
            let reply = dreamvm_etf::owned_to_etf(term).expect("owned to etf");
            let _ = reply_tx2.send(reply);
        }),
    ));
    let alias_tag2 = EtfTerm::List {
        elements: vec![EtfTerm::Atom(atom("alias"))],
        tail: Box::new(EtfTerm::Reference(alias2.to_erly())),
    };
    let req2 = EtfTerm::Tuple(vec![
        EtfTerm::Atom(atom("subscribe")),
        EtfTerm::Atom(atom("scope")),
    ]);
    send_managed_gen_call_with_tag(&vm, &transport, &dead_sub, req2, alias_tag2.clone());
    let dead_reply = reply_rx2
        .recv_timeout(Duration::from_secs(1))
        .expect("dead subscriber refusal");
    assert_eq!(
        dead_reply,
        EtfTerm::Tuple(vec![
            alias_tag2,
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("error")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(atom("pg_error")),
                    EtfTerm::Atom(atom("host")),
                ]),
            ]),
        ])
    );

    // 3. Invalid forms with live subscriber
    let live_sub = member_pid(&vm);

    // 1-tuple {subscribe}
    let call_ref1 = vm
        .identity_domain()
        .mint_ref([303, 0, 0])
        .expect("mint ref")
        .to_erly();
    let bad_req1 = EtfTerm::Tuple(vec![EtfTerm::Atom(atom("subscribe"))]);
    send_managed_gen_call_with_tag(
        &vm,
        &live_sub,
        &live_sub,
        bad_req1,
        EtfTerm::Reference(call_ref1.clone()),
    );
    let bad_reply1 = await_mailbox_message(&vm, &live_sub);
    assert_eq!(
        bad_reply1,
        EtfTerm::Tuple(vec![
            EtfTerm::Reference(call_ref1),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("error")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(atom("pg_error")),
                    EtfTerm::Atom(atom("host")),
                ]),
            ]),
        ])
    );

    // 2-tuple {subscribe, invalid_kind}
    let call_ref2 = vm
        .identity_domain()
        .mint_ref([304, 0, 0])
        .expect("mint ref")
        .to_erly();
    let bad_req2 = EtfTerm::Tuple(vec![
        EtfTerm::Atom(atom("subscribe")),
        EtfTerm::Atom(atom("not_a_valid_subscription")),
    ]);
    send_managed_gen_call_with_tag(
        &vm,
        &live_sub,
        &live_sub,
        bad_req2,
        EtfTerm::Reference(call_ref2.clone()),
    );
    let bad_reply2 = await_mailbox_message(&vm, &live_sub);
    assert_eq!(
        bad_reply2,
        EtfTerm::Tuple(vec![
            EtfTerm::Reference(call_ref2),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("error")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(atom("pg_error")),
                    EtfTerm::Atom(atom("host")),
                ]),
            ]),
        ])
    );

    // 3-tuple {subscribe, scope, extra}
    let call_ref3 = vm
        .identity_domain()
        .mint_ref([305, 0, 0])
        .expect("mint ref")
        .to_erly();
    let bad_req3 = EtfTerm::Tuple(vec![
        EtfTerm::Atom(atom("subscribe")),
        EtfTerm::Atom(atom("scope")),
        EtfTerm::Atom(atom("extra")),
    ]);
    send_managed_gen_call_with_tag(
        &vm,
        &live_sub,
        &live_sub,
        bad_req3,
        EtfTerm::Reference(call_ref3.clone()),
    );
    let bad_reply3 = await_mailbox_message(&vm, &live_sub);
    assert_eq!(
        bad_reply3,
        EtfTerm::Tuple(vec![
            EtfTerm::Reference(call_ref3),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("error")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(atom("pg_error")),
                    EtfTerm::Atom(atom("host")),
                ]),
            ]),
        ])
    );

    handle.shutdown();
}

#[test]
fn demonitor_stops_notifications() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, events) = spawn_host(&vm, &rt);

    let subscriber = member_pid(&vm);
    let (ref_, _snap) = rt
        .block_on(handle.monitor_scope(subscriber.to_erly()))
        .expect("monitor_scope");
    let ref_ = local_ref(&vm, &ref_);

    assert!(
        rt.block_on(handle.demonitor(ref_.clone())).unwrap(),
        "known ref removed"
    );
    assert!(
        !rt.block_on(handle.demonitor(ref_)).unwrap(),
        "unknown ref returns false"
    );

    rt.block_on(handle.join(group("workers"), vec![member_pid(&vm)]))
        .expect("join");
    assert!(
        await_events(&events, 5).is_empty(),
        "no notification after demonitor"
    );

    handle.shutdown();
}

/// Admitting a monitor is synchronous even though observing its reply is
/// asynchronous. If the calling process exits before polling its completion,
/// its exit cleanup is still ordered after the monitor command on the same
/// host lane and removes the task-owned subscription.
#[test]
fn dropped_monitor_completion_is_cleaned_up_without_leaking_notifications() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, events) = spawn_host(&vm, &rt);
    let subscriber = member_pid(&vm);

    // Constructing the future admits MonitorScope immediately. Dropping it
    // models a parked BIF completion being abandoned when its owner exits.
    let completion = handle.monitor_scope(subscriber.to_erly());
    drop(completion);
    handle
        .subscriber_down(subscriber)
        .expect("subscriber cleanup is admitted after the monitor");

    let member = member_pid(&vm);
    rt.block_on(handle.join(group("workers"), vec![member]))
        .expect("join after cleanup");
    // A following command is a FIFO barrier: by the time it replies, the host
    // has processed MonitorScope, SubscriberDown and Join in that order, so the
    // subscription was gone before the join could notify it.
    rt.block_on(handle.which_groups())
        .expect("host remains queryable");

    assert!(
        events.drain().is_empty(),
        "owner-exit cleanup must remove the admitted subscription even when \
         its completion future was never polled"
    );
    handle.shutdown();
}

// ---------------------------------------------------------------------------
// Member liveness: auto-removal of a dead member + duplicate-join multiplicity
// ---------------------------------------------------------------------------

/// A pid joined twice to the same group is listed twice (`pg` allows duplicate
/// joins -- the multiplicity is observable). A single `leave` removes exactly
/// one occurrence, leaving the pid still a member. This is OTP's
/// `pg:get_members` multiplicity contract: two `pg:join(S, G, P)` calls make
/// `get_members(S, G) =:= [P, P]`, and one `pg:leave(S, G, P)` leaves `[P]`
/// (verified against OTP 29.0.5).
#[test]
fn duplicate_join_is_observed_with_multiplicity() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);

    let pid = member_pid(&vm);
    rt.block_on(handle.join(group("g"), vec![pid.clone()]))
        .expect("join 1");
    rt.block_on(handle.join(group("g"), vec![pid.clone()]))
        .expect("join 2");

    assert_eq!(
        rt.block_on(handle.get_members(group("g"))).unwrap(),
        vec![pid.to_erly(), pid.to_erly()],
        "two joins list the pid twice"
    );

    // One leave removes one occurrence; the pid is still a member.
    assert!(
        rt.block_on(handle.leave(group("g"), vec![pid.clone()]))
            .expect("leave")
    );
    assert_eq!(
        rt.block_on(handle.get_members(group("g"))).unwrap(),
        vec![pid.to_erly()],
        "one leave removes exactly one occurrence"
    );

    handle.shutdown();
}

/// When a member process dies, the scope removes it from *every* group it
/// belonged to -- the auto-removal-on-death the scope's member monitoring
/// guarantees. This drives the explicit [`PgHostHandle::member_down`] entry
/// point (the member process here is still alive, so no monitor fires): the
/// host drops the pid from all groups in all scopes, exactly as OTP's scope
/// `gen_server` does on the member's `{'DOWN', ...}`
/// (`pg.erl::handle_info({'DOWN', ...})`).
///
/// Without that reaping a dead Phoenix.PubSub subscriber lingers in its groups
/// forever -- broadcasts keep targeting a dead mailbox. This is the
/// load-bearing membership-liveness invariant.
#[test]
fn dead_member_is_removed_from_all_its_groups() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);

    let member = member_pid(&vm);
    let bystander = member_pid(&vm);

    // The member joins three groups (one with multiplicity 2); a bystander
    // shares one group so we can prove only the dead pid is reaped.
    rt.block_on(handle.join(group("ga"), vec![member.clone()]))
        .expect("ga");
    rt.block_on(handle.join(group("gb"), vec![member.clone()]))
        .expect("gb1");
    rt.block_on(handle.join(group("gb"), vec![member.clone()]))
        .expect("gb2");
    rt.block_on(handle.join(group("gc"), vec![member.clone(), bystander.clone()]))
        .expect("gc");

    // The member died (the scheduler observed its DREAM process exit).
    handle.member_down(member.clone()).expect("member_down");

    // It is gone from every group -- including the one it joined twice.
    assert!(
        rt.block_on(handle.get_members(group("ga")))
            .unwrap()
            .is_empty(),
        "ga emptied"
    );
    assert!(
        rt.block_on(handle.get_members(group("gb")))
            .unwrap()
            .is_empty(),
        "gb emptied (both occurrences reaped)"
    );
    // The bystander survives in the shared group; only the dead pid left.
    assert_eq!(
        rt.block_on(handle.get_members(group("gc"))).unwrap(),
        vec![bystander.to_erly()],
        "gc keeps the live bystander, drops the dead member"
    );
    // which_groups reflects the now-empty groups being pruned.
    assert_eq!(
        rt.block_on(handle.which_groups()).unwrap(),
        vec![group("gc")],
        "ga/gb pruned, only gc remains"
    );

    handle.shutdown();
}

/// A `monitor_scope` subscriber sees a `{Ref, leave, Group, [Pid]}`
/// notification for each group a dead member leaves -- the death must fire the
/// same membership-change notification an explicit `pg:leave` would, so
/// Phoenix.Tracker observers learn the member is gone. OTP fires one `leave`
/// per group the pid was in (verified against OTP 29.0.5: a pid in two groups
/// produces two `leave` notifications on death).
#[test]
fn dead_member_fires_leave_notifications_to_subscribers() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, events) = spawn_host(&vm, &rt);

    let subscriber = member_pid(&vm);
    let (ref_, _snap) = rt
        .block_on(handle.monitor_scope(subscriber.to_erly()))
        .expect("monitor_scope");

    let member = member_pid(&vm);
    rt.block_on(handle.join(group("g1"), vec![member.clone()]))
        .expect("g1");
    rt.block_on(handle.join(group("g2"), vec![member.clone()]))
        .expect("g2");
    // Drain the two join notifications so we observe only the death's leaves.
    // Both joins must accumulate before we proceed -- under parallel load they
    // can arrive across separate service cycles, so wait for the full count
    // (generous budget) rather than returning on the first.
    let joins = await_n_events(&events, 2, 200);
    assert_eq!(joins.len(), 2, "two join notifications first: {joins:?}");

    handle.member_down(member.clone()).expect("member_down");

    // The death fires one leave per group (two total). They can arrive across
    // separate async service cycles, widened under the full-workspace parallel
    // load, so accumulate until both are in hand or a generous wall-clock budget
    // (~2s) elapses. The `len() == 2` assertion below still fails if a leave
    // genuinely never arrives -- only the transient staggering is tolerated.
    let drained = await_n_events(&events, 2, 200);
    assert_eq!(
        drained.len(),
        2,
        "two leave notifications (one per group): {drained:?}"
    );
    for ev in &drained {
        assert_eq!(
            ev.subscriber,
            subscriber.to_erly(),
            "routed to the subscriber"
        );
        let (action, _g, pids) = decode(&ev.notification);
        assert_eq!(action, "leave", "death fires a leave");
        assert_eq!(pids, vec![member.to_erly()], "the dead pid left");
        let EtfTerm::Tuple(elems) = &ev.notification else {
            unreachable!()
        };
        assert_eq!(
            elems[0],
            EtfTerm::Reference(ref_.clone()),
            "subscription ref"
        );
    }
    let groups: Vec<EtfTerm> = drained
        .iter()
        .map(|ev| decode(&ev.notification).1)
        .collect();
    assert!(groups.contains(&group("g1")) && groups.contains(&group("g2")));

    handle.shutdown();
}

/// A dead member is reaped independently in every scope it belonged to: the
/// member-down fan-out is node-level, mirroring OTP where each scope's
/// `gen_server` monitors its own members. A pid that joined `g` in two
/// independent scopes is removed from both on death.
#[test]
fn dead_member_is_reaped_across_independent_scopes() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);
    let s1 = atom("s1");
    let s2 = atom("s2");

    let member = member_pid(&vm);
    rt.block_on(handle.join_in(s1.clone(), group("g"), vec![member.clone()]))
        .expect("join s1");
    rt.block_on(handle.join_in(s2.clone(), group("g"), vec![member.clone()]))
        .expect("join s2");

    handle.member_down(member).expect("member_down");

    assert!(
        rt.block_on(handle.get_members_in(s1, group("g")))
            .unwrap()
            .is_empty(),
        "reaped from s1"
    );
    assert!(
        rt.block_on(handle.get_members_in(s2, group("g")))
            .unwrap()
            .is_empty(),
        "reaped from s2"
    );

    handle.shutdown();
}

// ---------------------------------------------------------------------------
// Peer connect / disconnect wiring (C3/C4 seam)
// ---------------------------------------------------------------------------

/// The peer-event entry points are accepted by the bridge and drive
/// `PgHost::handle_peer_connected` / `handle_peer_disconnected` without
/// crashing the task. The cross-node remote-view SYNC semantics themselves are
/// pinned by erly's oracle in `erly-pg-host-core`; here we verify the C6
/// wiring (the command reaches the host and the host stays live afterward).
#[test]
fn peer_connect_disconnect_are_wired_and_keep_the_host_live() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);

    handle
        .peer_connected(&NodeName::parse("dream2@127.0.0.1").unwrap())
        .expect("peer_connected accepted");
    handle
        .peer_disconnected(&NodeName::parse("dream2@127.0.0.1").unwrap())
        .expect("peer_disconnected accepted");

    // The host is still alive and serving queries after the peer events: a
    // local join still round-trips. (A disconnect of an unknown peer is a
    // no-op in PgHost, so local membership is unaffected.)
    let pid = member_pid(&vm);
    rt.block_on(handle.join(group("g"), vec![pid.clone()]))
        .expect("join after peer events");
    assert_eq!(
        rt.block_on(handle.get_members(group("g"))).unwrap(),
        vec![pid.to_erly()]
    );

    handle.shutdown();
}

// ---------------------------------------------------------------------------
// Per-scope identity: one resident process and one substrate per scope
// ---------------------------------------------------------------------------

/// Poll the test VM until `name` resolves to a registered pid, and return it.
fn await_registered_pid(vm: &PgTestVm, name: &Atom) -> DreamPid {
    for _ in 0..200 {
        if let Some(pid) = vm.registered_pid(name) {
            return pid;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the scope name {name:?} was never registered");
}

/// Two scopes are two resident processes and two substrates, and each scope's
/// cross-node protocol traffic carries its OWN pid as the distribution sender.
///
/// This is the multi-scope defect the substrate move exists to remove, and no
/// single-scope test can see it. `DreamSubstrateTx` records its self-pid
/// first-wins and stamps it as the `from` of every outbound `HostOp::Send`, so
/// one substrate shared across scopes would put the *first* scope's pid on the
/// second scope's `discover`. The peer records that sender as the scope's peer
/// pid and replies straight to it, collapsing two scopes into one identity on
/// the far side, with nothing local to notice.
///
/// The `discover` a peer's `NodeUp` triggers is the cheapest observable: it is
/// a remote send, so it lands in the scheduler's distribution outbox carrying
/// the exact `from` the scope's substrate supplied. The default scope never
/// enabled peer broadcast, so exactly the two scopes below speak.
#[test]
fn each_scope_speaks_from_its_own_pid() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);
    let s1 = atom("own_substrate_s1");
    let s2 = atom("own_substrate_s2");

    // Creates both scopes and puts each into peer-broadcast mode. The
    // which_groups round-trips are FIFO barriers: their replies mean the host
    // has finished creating and enabling each scope.
    handle
        .enable_peer_broadcast_in(s1.clone())
        .expect("enable s1");
    handle
        .enable_peer_broadcast_in(s2.clone())
        .expect("enable s2");
    rt.block_on(handle.which_groups_in(s1.clone()))
        .expect("s1 exists");
    rt.block_on(handle.which_groups_in(s2.clone()))
        .expect("s2 exists");

    // Each scope name resolves to its own resident process.
    let p1 = await_registered_pid(&vm, &s1);
    let p2 = await_registered_pid(&vm, &s2);
    assert_ne!(p1, p2, "two scopes must not share one resident process");

    let peer = NodeName::parse("own_substrate_peer@127.0.0.1").expect("valid peer node");
    handle.peer_connected(&peer).expect("peer_connected");

    // Accumulate until both scopes have spoken. Entries from other traffic are
    // kept out by matching on these two pids, so this stays honest if the
    // module's tests ever share one process.
    let mut from_s1 = false;
    let mut from_s2 = false;
    for _ in 0..200 {
        for sender in vm.take_dist_senders() {
            from_s1 |= sender == p1;
            from_s2 |= sender == p2;
        }
        if from_s1 && from_s2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        from_s1,
        "s1's discover must be sent from s1's own resident pid"
    );
    assert!(
        from_s2,
        "s2's discover must be sent from s2's own resident pid"
    );

    handle.shutdown();
}

// ---------------------------------------------------------------------------
// Inbound peer-broadcast over DREAM's wire (C7)
// ---------------------------------------------------------------------------

/// A fabricated peer scope pid on another node (the sender of an inbound
/// discover / local_data, exactly as DREAM's router decodes the `from` of a
/// REG_SEND to our scope name).
fn peer_pid(node: &str, id: u32) -> ErlPid {
    ErlPid::new(atom(node), id, 0, 1)
}

/// Poll a query until it satisfies `done` or `tries` short sleeps elapse. The
/// inbound `peer_message` is fire-and-forget (applied by the async task), so a
/// bounded retry is the deterministic way to observe it from a sync test.
fn await_until<T, F, Fut>(rt: &Runtime, mut query: F, done: impl Fn(&T) -> bool, tries: usize) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, HostRuntimeError>>,
{
    let mut last = rt.block_on(query()).expect("query ok");
    for _ in 0..tries {
        if done(&last) {
            return last;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        last = rt.block_on(query()).expect("query ok");
    }
    last
}

/// `enable_peer_broadcast` then an inbound discover + local_data delivered via
/// `peer_message` (the inbound REG_SEND path) populate the remote overlay, so a
/// remote member shows up in `get_members` while `get_local_members` stays
/// empty. This is the inbound half of the C7 cross-node wire: the discover /
/// local_data terms ride over DREAM's distribution (a REG_SEND to the scope
/// name), are routed to the host process, and feed `handle_peer_message`.
#[test]
fn inbound_peer_message_populates_remote_overlay() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);

    handle
        .enable_peer_broadcast()
        .expect("enable_peer_broadcast accepted");

    let peer = peer_pid("dream2@127.0.0.1", 10);
    let member = peer_pid("dream2@127.0.0.1", 11);

    // {discover, Peer, 1}
    handle
        .peer_message(EtfTerm::Tuple(vec![
            EtfTerm::Atom(atom("discover")),
            EtfTerm::Pid(peer.clone()),
            EtfTerm::SmallInteger(1),
        ]))
        .expect("inbound discover accepted");

    // {local_data, Peer, 1, #{g => [Member]}}
    handle
        .peer_message(EtfTerm::Tuple(vec![
            EtfTerm::Atom(atom("local_data")),
            EtfTerm::Pid(peer),
            EtfTerm::SmallInteger(1),
            EtfTerm::Map(vec![(
                group("g"),
                EtfTerm::List {
                    elements: vec![EtfTerm::Pid(member.clone())],
                    tail: Box::new(EtfTerm::Nil),
                },
            )]),
        ]))
        .expect("inbound local_data accepted");

    let members = await_until(
        &rt,
        || handle.get_members(group("g")),
        |m| !m.is_empty(),
        50,
    );
    assert_eq!(members, vec![member], "remote member in the overlay");
    assert!(
        rt.block_on(handle.get_local_members(group("g")))
            .unwrap()
            .is_empty(),
        "remote member is not local"
    );

    handle.shutdown();
}

#[test]
fn host_gone_after_shutdown() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);

    handle.shutdown();

    // After Shutdown the task breaks its loop and drops the command receiver.
    // A query issued afterwards eventually observes HostGone. Retry to let the
    // task wind down.
    let mut last = Ok(vec![]);
    for _ in 0..50 {
        last = rt.block_on(handle.which_groups());
        if last.is_err() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        matches!(last, Err(HostRuntimeError::HostGone)),
        "query after shutdown must report HostGone, got {last:?}"
    );
}

/// A stopped host must release the scope names it registered. Otherwise the
/// next host for the same node cannot bind `pg`, and peers keep sending to a
/// process that drops everything.
#[test]
fn shutdown_retires_the_scope_processes_and_releases_their_names() {
    let vm = PgTestVm::start();
    let rt = runtime();
    let (handle, _events) = spawn_host(&vm, &rt);
    rt.block_on(handle.which_groups())
        .expect("the default scope exists once the host answers");
    let registered = |vm: &PgTestVm| {
        for _ in 0..200 {
            if vm.registered_pid(&atom("pg")).is_some() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    };
    assert!(registered(&vm), "the host binds its default scope name");

    handle.shutdown();

    for _ in 0..200 {
        if vm.registered_pid(&atom("pg")).is_none() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the stopped host left its scope process registered as `pg`");
}

// ---------------------------------------------------------------------------
// P2: a panicking supervised host task must die loudly, not silently.
// ---------------------------------------------------------------------------

// NOTE: both assertions (P2 "reported not silent" and P4 "payload bounded")
// live in ONE test because `supervise::test_hook` is a process-global static;
// two tests that each `install`/`clear` it would race under cargo's parallel
// runner and clobber each other's hook. Driving both panics through a single
// installed hook keeps the observation deterministic.
#[test]
fn supervised_host_task_panic_is_reported_loudly_and_bounded() {
    // P2: pre-fix, every host spawned its drive task with a bare `runtime.spawn`
    // and dropped the JoinHandle, so a panicked task vanished -- peers saw only
    // a closed channel with no reason. `spawn_supervised` owns the handle and
    // surfaces the panic. Observe it via the test hook (a tracing subscriber
    // would not reach the watcher task on another worker thread).
    //
    // P4: the reported payload is capped at MAX_PANIC_MSG_BYTES, so a runaway
    // panic message cannot bloat the surfacing log line.
    use std::time::Duration;

    use crate::supervise::{self, test_hook};

    let runtime = Runtime::new().expect("multi-thread runtime");

    // A multi-capture hook (no `take()`): both supervised panics are forwarded.
    let (tx, rx) =
        std::sync::mpsc::channel::<(&'static str, dreamvm_resources::RustPanicMessage)>();
    test_hook::install(move |panic| {
        let _ = tx.send((panic.service, panic.payload.clone()));
    });

    runtime.block_on(async {
        let handle = tokio::runtime::Handle::current();
        supervise::spawn_supervised(&handle, "test_service", None, async {
            panic!("boom in the host task");
        });
        supervise::spawn_supervised(&handle, "flood", None, async {
            // 10 KB panic message, far over the 256-byte cap.
            panic!("{}", "x".repeat(10_000));
        });
    });

    // The watchers await their JoinHandles on runtime workers; collect both
    // reports within a bounded window.
    let mut reports = Vec::new();
    while reports.len() < 2 {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(r) => reports.push(r),
            Err(_) => break,
        }
    }
    test_hook::clear();

    assert_eq!(
        reports.len(),
        2,
        "both panicked supervised tasks must be reported (pre-fix: never); got {reports:?}"
    );

    // P4: every reported payload is bounded, regardless of panic message size.
    for (service, payload) in &reports {
        assert!(
            payload.as_bytes().len() <= dreamvm_resources::MAX_PANIC_MSG_BYTES,
            "the reported payload for {service:?} must be bounded to {} bytes, got {}",
            dreamvm_resources::MAX_PANIC_MSG_BYTES,
            payload.as_bytes().len()
        );
    }

    // P2: the short-message report carries the service label and the payload.
    let short = reports
        .iter()
        .find(|(service, _)| *service == "test_service")
        .expect("the test_service report must be present");
    assert!(
        short.1.as_str().contains("boom in the host task"),
        "the report must carry the panic payload; got {:?}",
        short.1
    );
}

// ---------------------------------------------------------------------------
// Supervised host task outcomes retain the backing resident generation. A
// panic carries {rust_panic, Msg}, cancellation stays distinct, and clean
// completion acknowledges retirement without selecting a live exit.
// ---------------------------------------------------------------------------

fn supervised_route_fixture() -> (
    ProcessTable,
    DreamPid,
    std::sync::mpsc::Receiver<HostOp>,
    crate::supervise::HostExitRoute,
) {
    let domain = VmIdentityDomain::new();
    let mut table = ProcessTable::new_in_domain(Arc::new(AtomTable::default()), domain.clone());
    let pid = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("reserve exact test resident")
        .publish(&mut table);
    let (host_op_tx, host_op_rx) = std::sync::mpsc::channel::<HostOp>();
    let sender = HostOpSender::without_wake_in_domain(host_op_tx, domain)
        .with_pid_directory(table.pid_directory_handle());
    let route = crate::supervise::HostExitRoute::terminal_producer(pid.clone(), sender);
    (table, pid, host_op_rx, route)
}

/// A panicking task that was handed a [`HostExitRoute`] pushes exactly one
/// generation-bound `SupervisedHostTaskStopped::Panicked` effect so the
/// scheduler can select the exact host lifecycle transition.
#[test]
fn supervised_task_panic_with_exit_route_pushes_rust_panic_terminate() {
    use std::time::Duration;

    use dreamvm_node_substrate::{ResidentHostOp, SupervisedHostTaskOutcome};

    use crate::supervise;

    let runtime = Runtime::new().expect("multi-thread runtime");
    let (table, host_pid, host_op_rx, route) = supervised_route_fixture();
    let generation = table
        .pid_directory_handle()
        .directory_generation(&host_pid)
        .expect("the watcher route captures one live generation");

    runtime.block_on(async {
        let handle = tokio::runtime::Handle::current();
        supervise::spawn_supervised(&handle, "exit_route_service", Some(route), async {
            panic!("boom with a route");
        });
    });

    // The watcher runs on a runtime worker; wait (bounded) for the push.
    let op = host_op_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("a panic with an exit route must push one resident outcome");

    match op {
        HostOp::Resident {
            subject,
            generation: found_generation,
            op,
        } => {
            let ResidentHostOp::SupervisedHostTaskStopped {
                role: dreamvm_node_substrate::SupervisedHostTaskRole::TerminalProducer,
                outcome,
            } = *op
            else {
                panic!("expected one exact supervised panic outcome, got {op:?}");
            };
            assert_eq!(
                subject.to_erly(),
                host_pid.to_erly(),
                "the exit targets the backing host pid"
            );
            assert_eq!(found_generation, generation);

            match outcome {
                SupervisedHostTaskOutcome::Panicked { message } => {
                    assert_eq!(message.as_str(), "boom with a route");
                }
                other => panic!("expected a selected panic payload, got {other:?}"),
            }
        }
        other => panic!("expected one exact supervised panic outcome, got {other:?}"),
    }

    // Exactly one op: no spurious follow-up.
    assert!(
        host_op_rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "a single panic pushes exactly one resident outcome"
    );
}

#[test]
fn supervised_task_abort_pushes_exactly_one_cancelled_outcome() {
    use std::time::Duration;

    use dreamvm_node_substrate::{ResidentHostOp, SupervisedHostTaskOutcome};

    let runtime = Runtime::new().expect("multi-thread runtime");
    let (table, host_pid, host_op_rx, route) = supervised_route_fixture();
    let generation = table
        .pid_directory_handle()
        .directory_generation(&host_pid)
        .expect("the watcher route captures one live generation");

    runtime.block_on(async {
        let (watcher, abort) = crate::supervise::spawn_supervised_abortable(
            &tokio::runtime::Handle::current(),
            "cancelled_service",
            Some(route),
            std::future::pending(),
        );
        abort.abort();
        watcher.await.expect("the cancellation watcher completes");
    });

    assert!(matches!(
        host_op_rx.recv_timeout(Duration::from_secs(5)),
        Ok(HostOp::Resident {
            subject,
            generation: found_generation,
            op,
        }) if subject == host_pid
            && found_generation == generation
            && matches!(
                *op,
                ResidentHostOp::SupervisedHostTaskStopped {
                    role: dreamvm_node_substrate::SupervisedHostTaskRole::TerminalProducer,
                    outcome: SupervisedHostTaskOutcome::Cancelled,
                }
            )
    ));
    assert!(
        host_op_rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "one aborted task pushes one cancellation outcome"
    );
}

#[test]
fn retired_supervised_watcher_route_is_inert() {
    use dreamvm_sched::RootRustHostConfig;

    let runtime = Runtime::new().expect("multi-thread runtime");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let (host, _inbound) = crate::file_host::SupervisedFileHost::new();
    let host_pid = scheduler
        .admit_root_rust_host(
            host,
            RootRustHostConfig::new(SpawnOpts::default(), "file_server"),
        )
        .expect("admit the real host attachment");
    let generation = scheduler
        .test_resident_generation(&host_pid)
        .expect("the original route binds one live generation");
    let canonical_sender = scheduler.host_op_sender();
    let route =
        crate::supervise::HostExitRoute::terminal_producer(host_pid.clone(), canonical_sender);
    scheduler.reap_failed_hosted_service_start(&host_pid);
    assert!(!scheduler.test_contains_resident(&host_pid));
    let (replacement_host, _replacement_inbound) = crate::file_host::SupervisedFileHost::new();
    let replacement = scheduler
        .admit_root_rust_host(
            replacement_host,
            RootRustHostConfig::new(SpawnOpts::default(), "file_server"),
        )
        .expect("admit replacement host");
    let replacement_generation = scheduler
        .test_resident_generation(&replacement)
        .expect("replacement live generation");
    assert_ne!(generation, replacement_generation);

    runtime.block_on(async {
        let (watcher, abort) = crate::supervise::spawn_supervised_abortable(
            &tokio::runtime::Handle::current(),
            "stale_cancelled_service",
            Some(route),
            std::future::pending(),
        );
        abort.abort();
        watcher.await.expect("the stale watcher itself completes");
    });

    // The original route submits its captured PID and generation directly to
    // the canonical consumer. No old generation has live or retained-close
    // authority after the exact resident has physically retired.
    assert_eq!(scheduler.test_resident_generation(&host_pid), None);
    for _ in 0..100 {
        let _ = scheduler.run_one();
    }
    assert!(!scheduler.test_contains_resident(&host_pid));
    assert!(scheduler.test_contains_resident(&replacement));
    assert_eq!(
        scheduler.test_resident_generation(&replacement),
        Some(replacement_generation)
    );
}

/// A clean terminal producer acknowledges the original generation's retirement.
/// This receipt completes an existing deferred close; it cannot select an exit
/// for a live process.
#[test]
fn supervised_terminal_producer_clean_exit_reports_original_retirement() {
    use std::time::Duration;

    use crate::supervise;

    let runtime = Runtime::new().expect("multi-thread runtime");
    let (table, host_pid, host_op_rx, route) = supervised_route_fixture();
    let generation = table
        .pid_directory_handle()
        .directory_generation(&host_pid)
        .unwrap();

    runtime.block_on(async {
        let watcher = supervise::spawn_supervised_tracked(
            &tokio::runtime::Handle::current(),
            "clean_service",
            Some(route),
            async { /* returns cleanly */ },
        );
        watcher.await.expect("the clean watcher completes");
    });

    match host_op_rx.recv_timeout(Duration::from_secs(5)).unwrap() {
        HostOp::Resident {
            subject,
            generation: found_generation,
            op,
        } if matches!(
            *op,
            dreamvm_node_substrate::ResidentHostOp::CompleteHostedExitOwned
        ) =>
        {
            assert_eq!(subject, host_pid);
            assert_eq!(found_generation, generation);
        }
        other => panic!("expected only original retirement completion, got {other:?}"),
    }
    assert_eq!(
        table.pid_directory_handle().directory_generation(&host_pid),
        Some(generation)
    );
    assert!(
        host_op_rx.try_recv().is_err(),
        "no exit selection follows retirement"
    );
}

//! Fixed-work loopback consumer for the peer's reverse-exit fan-out.
//!
//! Run one row per process with `scalar <rounds>` or `abnormal <rounds>`. The
//! handshake is setup; the measured interval covers relationship insertion,
//! `notify_local_exit`, output draining, decoded-frame validation, and the
//! terminal wire barrier. Whole-command counters also include setup and Tokio.
//! `work_digest` is a receipt over the decoded messages, not an isolated timing
//! or allocation metric. Link exits carry the same valid five-field sequence
//! trace token; monitor exits remain tokenless.
//!
//! The inbound-monitor modes send real loopback `MONITOR_P` frames through a
//! `PeerConnection`, decode and admit them to the inbox, then use ordinary
//! binding, demonitor, noproc, or local-exit paths and validate terminal
//! frames. This component fixture binds its inbox to a standalone VM identity
//! distinct from the two distribution handshake endpoints. It exercises the
//! real wire codec, inbox admission, and per-peer relationship table, but
//! bypasses production node peer selection and registered-name lookup; it is
//! not an end-to-end named-VM or OTP distribution qualification. The handshake
//! node names and the bound inbox identity are asserted separately in the
//! fixture. `monitor-steady-bind-exit` reuses one established peer pair for
//! multiple cohorts. The external command includes connection setup, frame
//! sends, inbox publication, frame validation, and peer teardown.
//! `monitor-pid-demonitor-exit <population>` admits PID-target rows, sends a
//! real inbound `DEMONITOR_P` for the middle row, then exits the target and
//! validates the remaining ordered monitor exits. The steady mode accepts
//! `<population> <cohorts>` and reuses the same refs and peer pair; aggregate
//! admitted rows are bounded at 16,384. Inbound populations are bounded at
//! 4,096. Both modes print one fixed work-count line and one exact digest line.

#![allow(missing_docs)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::{DistClient, DistServer, PeerConnection};
use dreamvm_process::DistMonitorTarget;
use dreamvm_resources::{
    DistEvent as DreamDistEvent, DistInbox, DistInboxReceiver, DistInboxSender,
};
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef, VmIdentityDomain};
use erly_erldist_tokio::{DistEvent, DistMessage, MonitorTarget};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};

const COOKIE: &str = "dreamvm_exit_fanout_bench";
const LOOPBACK_CLIENT_NODE: &str = "fanout_client@127.0.0.1";
const LOOPBACK_SERVER_NODE: &str = "fanout_server@127.0.0.1";
const LINK_COUNT: usize = 8;
const MONITOR_COUNT: usize = 8;
const LARGE_REASON_BYTES: usize = 16 * 1024;
const DEFAULT_ROUNDS: u32 = 32;
const MAX_ROUNDS: u32 = 256;
const READ_WINDOW: Duration = Duration::from_millis(50);
const WORKLOAD_DEADLINE: Duration = Duration::from_secs(120);
const MAX_INBOUND_MONITORS: usize = 4096;
const MAX_MONITOR_COHORTS: u32 = 64;
const MAX_MONITOR_OPERATIONS: usize = 16_384;

#[derive(Clone, Copy)]
enum Row {
    Scalar,
    Abnormal,
}

impl Row {
    fn parse(value: &str) -> Self {
        match value {
            "scalar" => Self::Scalar,
            "abnormal" => Self::Abnormal,
            _ => panic!("row must be `scalar` or `abnormal`"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Scalar => "scalar",
            Self::Abnormal => "abnormal",
        }
    }

    fn reason(self, round: u32) -> EtfTerm {
        match self {
            Self::Scalar => EtfTerm::Atom(Atom::known("fanout_exit")),
            Self::Abnormal => {
                let mut bytes = vec![0x5a; LARGE_REASON_BYTES];
                bytes[..4].copy_from_slice(&round.to_be_bytes());
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("error")),
                    EtfTerm::Binary(bytes),
                ])
            }
        }
    }
}

#[derive(Clone)]
struct PeerIds {
    local: DreamPid,
    local_wire: ErlPid,
    trace_token: EtfTerm,
    links: Vec<ErlPid>,
    monitors: Vec<(ErlRef, ErlPid)>,
    barrier: DreamPid,
    barrier_wire: ErlPid,
}

fn peer_ids(client_node: &NodeName, server_node: &NodeName) -> PeerIds {
    let client_atom: Atom = client_node.as_str().parse().expect("client node atom");
    let server_atom: Atom = server_node.as_str().parse().expect("server node atom");
    let local_wire = ErlPid::new(client_atom, 10, 0, 1);
    let local = DreamPid::external(local_wire.clone());
    let trace_token = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(1),
        EtfTerm::Atom(Atom::known("fanout_trace")),
        EtfTerm::Integer(42),
        EtfTerm::Pid(local_wire.clone()),
        EtfTerm::Integer(1),
    ]);
    let links = (0..LINK_COUNT)
        .map(|index| ErlPid::new(server_atom.clone(), 100 + index as u32, 0, 1))
        .collect();
    let monitors = (0..MONITOR_COUNT)
        .map(|index| {
            let reference = ErlRef::new(server_atom.clone(), 1, &[200 + index as u32])
                .expect("valid benchmark monitor reference");
            let watcher = ErlPid::new(server_atom.clone(), 300 + index as u32, 0, 1);
            (reference, watcher)
        })
        .collect();
    let barrier_wire = ErlPid::new(server_atom, 400, 0, 1);

    PeerIds {
        local,
        local_wire,
        trace_token,
        links,
        monitors,
        barrier: DreamPid::external(barrier_wire.clone()),
        barrier_wire,
    }
}

async fn connected_peers() -> (PeerConnection, PeerConnection, PeerIds) {
    let client_name = NodeName::parse(LOOPBACK_CLIENT_NODE).expect("client node name");
    let server_name = NodeName::parse(LOOPBACK_SERVER_NODE).expect("server node name");
    let mut server = DistServer::new(server_name.as_str(), COOKIE).expect("construct server");
    let mut listener = server
        .bind_without_epmd("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind loopback distribution listener");
    let address = SocketAddr::from(([127, 0, 0, 1], listener.epmd_registered_port()));
    let client = DistClient::new(client_name.as_str(), COOKIE).expect("construct client");
    let accepting = server.accept_peer(&mut listener);
    let connecting = client.connect_peer_at(&server_name, address);
    let (accepted, connected) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(accepting, connecting)
    })
    .await
    .expect("loopback distribution handshake timed out");
    let (_, receiver) = accepted.expect("accept loopback distribution peer");
    let sender = connected.expect("connect loopback distribution peer");
    let ids = peer_ids(&client_name, &server_name);
    (sender, receiver, ids)
}

fn insert_relationships(peer: &mut PeerConnection, ids: &PeerIds) {
    for remote in &ids.links {
        peer.dist_links.insert(ids.local.clone(), remote.clone());
    }
    for (reference, watcher) in &ids.monitors {
        peer.dist_monitors
            .insert(reference.clone(), ids.local.clone(), watcher.clone());
    }
}

async fn flush_pending(peer: &mut PeerConnection, deadline: Instant) {
    while peer.pending_write_bytes() != 0 {
        assert!(Instant::now() < deadline, "loopback output did not drain");
        peer.backstop_flush().expect("flush pending control output");
        if peer.pending_write_bytes() != 0 {
            tokio::task::yield_now().await;
        }
    }
}

fn digest_bytes(digest: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *digest ^= u64::from(*byte);
        *digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

fn digest_u32(digest: &mut u64, value: u32) {
    digest_bytes(digest, &value.to_be_bytes());
}

fn digest_pid(digest: &mut u64, pid: &ErlPid) {
    digest_bytes(digest, pid.node().as_str().as_bytes());
    digest_u32(digest, pid.id());
    digest_u32(digest, pid.serial());
    digest_u32(digest, pid.creation());
}

fn digest_ref(digest: &mut u64, reference: &ErlRef) {
    digest_bytes(digest, reference.node().as_str().as_bytes());
    digest_u32(digest, reference.creation());
    digest_u32(digest, reference.ids().len() as u32);
    for id in reference.ids() {
        digest_u32(digest, *id);
    }
}

fn verify_reason(actual: &EtfTerm, expected: &EtfTerm, digest: &mut u64) {
    match (actual, expected) {
        (EtfTerm::Atom(actual), EtfTerm::Atom(expected)) => {
            assert_eq!(actual, expected, "decoded exit reason atom");
            digest_bytes(digest, &[0]);
            digest_bytes(digest, actual.as_str().as_bytes());
        }
        (EtfTerm::SmallInteger(actual), EtfTerm::SmallInteger(expected)) => {
            assert_eq!(actual, expected, "decoded small integer term");
            digest_bytes(digest, &[6, *actual]);
        }
        (EtfTerm::Integer(actual), EtfTerm::Integer(expected)) => {
            assert_eq!(actual, expected, "decoded integer term");
            digest_bytes(digest, &[7]);
            digest_bytes(digest, &actual.to_be_bytes());
        }
        (EtfTerm::Pid(actual), EtfTerm::Pid(expected)) => {
            assert_eq!(actual, expected, "decoded pid term");
            digest_bytes(digest, &[8]);
            digest_pid(digest, actual);
        }
        (EtfTerm::Binary(actual), EtfTerm::Binary(expected)) => {
            assert_eq!(actual.len(), expected.len(), "decoded binary reason length");
            digest_bytes(digest, &[1]);
            for (actual, expected) in actual.iter().zip(expected) {
                assert_eq!(actual, expected, "decoded binary reason byte");
                digest_bytes(digest, std::slice::from_ref(actual));
            }
        }
        (EtfTerm::Tuple(actual), EtfTerm::Tuple(expected)) => {
            assert_eq!(actual.len(), expected.len(), "decoded reason tuple arity");
            digest_bytes(digest, &[2]);
            for (actual, expected) in actual.iter().zip(expected) {
                verify_reason(actual, expected, digest);
            }
        }
        _ => panic!("decoded exit reason had a different ETF shape"),
    }
}

fn verify_fanout_message(
    message: &DistMessage,
    index: usize,
    ids: &PeerIds,
    expected_reason: &EtfTerm,
    expected_trace_token: &EtfTerm,
    digest: &mut u64,
) {
    if index < LINK_COUNT {
        let target = &ids.links[index];
        let DistMessage::PayloadExit {
            from,
            to,
            reason,
            trace_token,
        } = message
        else {
            panic!("expected payload link-exit at fanout index {index}: {message:?}");
        };
        assert_eq!(from, &ids.local_wire, "link-exit sender");
        assert_eq!(to, target, "link-exit recipient order");
        let Some(trace_token) = trace_token else {
            panic!("expected link-death trace token");
        };
        digest_bytes(digest, &[3]);
        digest_pid(digest, from);
        digest_pid(digest, to);
        verify_reason(reason, expected_reason, digest);
        verify_reason(trace_token, expected_trace_token, digest);
        return;
    }

    let monitor_index = index - LINK_COUNT;
    let (reference, watcher) = &ids.monitors[monitor_index];
    let DistMessage::PayloadMonitorPExit {
        from,
        to,
        ref_,
        reason,
    } = message
    else {
        panic!("expected payload monitor-exit at fanout index {index}: {message:?}");
    };
    let MonitorTarget::Pid(monitored) = from else {
        panic!("expected monitored pid target, received {from:?}");
    };
    assert_eq!(monitored, &ids.local_wire, "monitor-exit monitored pid");
    assert_eq!(to, watcher, "monitor watcher order");
    assert_eq!(ref_, reference, "monitor reference");
    digest_bytes(digest, &[4]);
    digest_pid(digest, monitored);
    digest_pid(digest, to);
    digest_ref(digest, ref_);
    verify_reason(reason, expected_reason, digest);
}

async fn verify_wire(
    mut receiver: PeerConnection,
    rounds: u32,
    ids: PeerIds,
    expected_reasons: Vec<EtfTerm>,
) -> (usize, u64) {
    let deadline = Instant::now() + WORKLOAD_DEADLINE;
    let fanout_per_round = LINK_COUNT + MONITOR_COUNT;
    let expected_fanout = rounds as usize * fanout_per_round;
    let mut received = 0usize;
    let mut barrier_seen = false;
    let mut digest = 0xcbf2_9ce4_8422_2325;

    while !barrier_seen {
        assert!(Instant::now() < deadline, "loopback receiver timed out");
        let events = receiver
            .poll_events(READ_WINDOW)
            .await
            .expect("poll loopback exit fanout");
        for event in events {
            match event {
                DistEvent::Message(message) if !barrier_seen => {
                    if received < expected_fanout {
                        let round = received / fanout_per_round;
                        let index = received % fanout_per_round;
                        verify_fanout_message(
                            &message,
                            index,
                            &ids,
                            &expected_reasons[round],
                            &ids.trace_token,
                            &mut digest,
                        );
                        received += 1;
                    } else {
                        assert!(
                            matches!(
                                &*message,
                                DistMessage::Link { from, to }
                                    if from == &ids.local_wire && to == &ids.barrier_wire
                            ),
                            "expected terminal link barrier, received {message:?}"
                        );
                        digest_bytes(&mut digest, &[5]);
                        digest_pid(&mut digest, &ids.local_wire);
                        digest_pid(&mut digest, &ids.barrier_wire);
                        barrier_seen = true;
                    }
                }
                DistEvent::Tick if !barrier_seen => {}
                DistEvent::Message(message) => {
                    panic!("unexpected frame after terminal barrier: {message:?}")
                }
                event => panic!("unexpected distribution event: {event:?}"),
            }
        }
    }

    assert_eq!(received, expected_fanout, "exact reverse-exit frame count");
    (received, digest)
}

struct InboundMonitorFixture {
    records: Vec<(ErlRef, ErlPid)>,
    digest: u64,
}

struct InboundMonitorContext {
    target: DreamPid,
    local_node: Atom,
    inbox_sender: DistInboxSender,
    inbox: DistInboxReceiver,
    atom_table: Arc<AtomTable>,
}

fn inbound_monitor_context(receiver: &mut PeerConnection) -> InboundMonitorContext {
    // This benchmark keeps both ends of the loopback connection in one host
    // process. The sender's PeerConnection already retains an external lease
    // for the server handshake name, so the inbox uses the ordinary standalone
    // VM identity instead of claiming that same node as local a second time.
    let domain = VmIdentityDomain::new();
    let local_node = domain.wire_identity().atom().clone();
    assert_eq!(
        receiver.peer_name().as_str(),
        LOOPBACK_CLIENT_NODE,
        "receiver is bound to the actual loopback client handshake peer"
    );
    assert_ne!(
        local_node.as_str(),
        LOOPBACK_CLIENT_NODE,
        "standalone inbox identity differs from the client handshake name"
    );
    assert_ne!(
        local_node.as_str(),
        LOOPBACK_SERVER_NODE,
        "standalone inbox identity differs from the server handshake name"
    );
    let target = domain.mint_pid(500, 0).expect("fixed local monitor target");
    assert!(
        target.local_parts(&domain).is_some(),
        "monitor target belongs to the inbox VM identity domain"
    );
    assert_eq!(
        target.to_erly().node(),
        &local_node,
        "monitor target carries the inbox VM wire identity"
    );
    let (inbox_sender, inbox) = DistInbox::new_in_domain(domain.clone());
    receiver
        .bind_inbound_domain(&domain)
        .expect("bind real peer to the inbox's VM domain");
    InboundMonitorContext {
        target,
        local_node,
        inbox_sender,
        inbox,
        atom_table: Arc::new(AtomTable::new(1024)),
    }
}

#[derive(Clone, Copy)]
enum InboundMonitorWorkload {
    BindThenExit,
    MissingNameReply,
    DuplicateNameReply,
    PidDemonitorThenExit,
    SteadyNameBindThenExit,
}

impl InboundMonitorWorkload {
    fn label(self) -> &'static str {
        match self {
            Self::BindThenExit => "name-bind-exit",
            Self::MissingNameReply => "name-noproc",
            Self::DuplicateNameReply => "name-duplicate-noproc",
            Self::PidDemonitorThenExit => "pid-demonitor-exit",
            Self::SteadyNameBindThenExit => "name-steady-bind-exit",
        }
    }

    fn is_pid_target(self) -> bool {
        matches!(self, Self::PidDemonitorThenExit)
    }
}

fn inbound_monitor_records(
    ids: &PeerIds,
    population: usize,
    duplicates: bool,
) -> Vec<(ErlRef, ErlPid)> {
    let remote_node = ids.local_wire.node().clone();
    (0..population)
        .map(|index| {
            let reference_id = if duplicates { 1 } else { index as u32 + 1 };
            let reference = ErlRef::new(remote_node.clone(), 1, &[reference_id])
                .expect("valid fixed inbound monitor ref");
            let watcher = ErlPid::new(remote_node.clone(), 10_000 + index as u32, 0, 1);
            (reference, watcher)
        })
        .collect()
}

async fn admit_inbound_monitors(
    sender: &mut PeerConnection,
    receiver: &mut PeerConnection,
    ids: &PeerIds,
    context: &mut InboundMonitorContext,
    population: usize,
    duplicates: bool,
    pid_target: bool,
) -> InboundMonitorFixture {
    let records = inbound_monitor_records(ids, population, duplicates);
    let name = Atom::known("selected_inbound_worker");
    let wire_target = if pid_target {
        DistMonitorTarget::Pid(context.target.clone())
    } else {
        DistMonitorTarget::Name {
            node: context.local_node.clone(),
            name: name.clone(),
        }
    };
    for (reference, watcher) in &records {
        sender
            .send_monitor_p(
                &DreamPid::external(watcher.clone()),
                &wire_target,
                DreamRef::external(reference.clone()),
            )
            .await
            .expect("send a real loopback MONITOR_P request");
    }
    flush_pending(sender, Instant::now() + WORKLOAD_DEADLINE).await;

    let deadline = Instant::now() + WORKLOAD_DEADLINE;
    let mut routed = 0;
    while routed < population {
        assert!(
            Instant::now() < deadline,
            "inbound monitor admission timed out"
        );
        let events = receiver
            .poll_events(READ_WINDOW)
            .await
            .expect("decode inbound MONITOR_P frames from the loopback peer");
        if events.is_empty() {
            continue;
        }
        let outcome = receiver
            .route_events_to_inbox(events, &context.inbox_sender, &context.atom_table)
            .await
            .expect("admit decoded inbound monitor relationships");
        assert!(outcome.closed.is_none(), "inbound peer remains connected");
        routed += outcome.routed;
    }
    assert_eq!(routed, population, "exact monitor admission count");

    let mut digest = 0xcbf2_9ce4_8422_2325;
    for (reference, watcher) in &records {
        let event = context
            .inbox
            .take_front()
            .expect("inbound monitor reaches the scheduler inbox");
        match (pid_target, event) {
            (true, DreamDistEvent::MonitorP { to, ref_, by, .. }) => {
                assert_eq!(to, context.target, "local pid target is retained");
                assert_eq!(ref_.to_erly(), *reference, "wire ref is retained");
                assert_eq!(by.to_erly(), *watcher, "remote watcher is retained");
            }
            (
                false,
                DreamDistEvent::MonitorPName {
                    name: actual_name,
                    ref_,
                    by,
                    ..
                },
            ) => {
                assert_eq!(actual_name, name.as_str(), "registered name is retained");
                assert_eq!(ref_.to_erly(), *reference, "wire ref is retained");
                assert_eq!(by.to_erly(), *watcher, "remote watcher is retained");
            }
            (true, other) => panic!("expected inbound pid monitor event, got {other:?}"),
            (false, other) => panic!("expected inbound name monitor event, got {other:?}"),
        }
        digest_ref(&mut digest, reference);
        digest_pid(&mut digest, watcher);
    }
    assert!(
        context.inbox.take_front().is_none(),
        "exact inbound event count"
    );
    assert_eq!(receiver.dist_monitors.len(), population);

    InboundMonitorFixture { records, digest }
}

async fn demonitor_inbound_monitor(
    sender: &mut PeerConnection,
    receiver: &mut PeerConnection,
    context: &mut InboundMonitorContext,
    reference: &ErlRef,
    watcher: &ErlPid,
    population_after: usize,
) {
    let target = DistMonitorTarget::Pid(context.target.clone());
    sender
        .send_demonitor_p_target(
            &DreamPid::external(watcher.clone()),
            &target,
            &DreamRef::external(reference.clone()),
        )
        .await
        .expect("send a real loopback DEMONITOR_P request");
    flush_pending(sender, Instant::now() + WORKLOAD_DEADLINE).await;

    let deadline = Instant::now() + WORKLOAD_DEADLINE;
    let mut routed = 0;
    while routed == 0 {
        assert!(Instant::now() < deadline, "inbound demonitor timed out");
        let events = receiver
            .poll_events(READ_WINDOW)
            .await
            .expect("decode inbound DEMONITOR_P frame from loopback peer");
        if events.is_empty() {
            continue;
        }
        let outcome = receiver
            .route_events_to_inbox(events, &context.inbox_sender, &context.atom_table)
            .await
            .expect("admit decoded inbound demonitor");
        assert!(outcome.closed.is_none(), "demonitor peer remains connected");
        routed += outcome.routed;
    }
    assert_eq!(routed, 1, "one DEMONITOR_P event was routed");
    assert!(
        matches!(
            context.inbox.take_front(),
            Some(DreamDistEvent::DemonitorP { to, ref_ })
                if to == context.target && ref_.to_erly() == *reference
        ),
        "the PID target and ref reach the inbox in order"
    );
    assert!(
        context.inbox.take_front().is_none(),
        "one demonitor event only"
    );
    assert_eq!(receiver.dist_monitors.len(), population_after);
    assert!(
        !receiver.dist_monitors.contains(reference),
        "the routed demonitor removed exactly its reference"
    );
}

fn verify_monitor_exit(
    message: &DistMessage,
    reference: &ErlRef,
    watcher: &ErlPid,
    target: &MonitorTarget,
    reason: &EtfTerm,
    digest: &mut u64,
) {
    let (from, to, actual_ref, actual_reason) = match message {
        DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason,
        }
        | DistMessage::PayloadMonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => (from, to, ref_, reason),
        other => panic!("expected monitor-exit response, received {other:?}"),
    };
    assert_eq!(from, target, "original pid-or-name target");
    assert_eq!(to, watcher, "remote watcher identity");
    assert_eq!(actual_ref, reference, "monitor ref identity");
    verify_reason(actual_reason, reason, digest);
    digest_ref(digest, actual_ref);
    digest_pid(digest, to);
}

async fn receive_monitor_exits(
    sender: &mut PeerConnection,
    ids: &PeerIds,
    barrier_from: &ErlPid,
    responses: &[(ErlRef, ErlPid)],
    monitor_target: &MonitorTarget,
    reason: &EtfTerm,
    digest: &mut u64,
) {
    let deadline = Instant::now() + WORKLOAD_DEADLINE;
    let mut received = 0;
    let mut barrier_seen = false;
    while !barrier_seen {
        assert!(Instant::now() < deadline, "monitor-exit receiver timed out");
        let events = sender
            .poll_events(READ_WINDOW)
            .await
            .expect("poll loopback monitor-exit frames");
        for event in events {
            match event {
                DistEvent::Message(message) if received < responses.len() => {
                    let (reference, watcher) = &responses[received];
                    verify_monitor_exit(
                        &message,
                        reference,
                        watcher,
                        monitor_target,
                        reason,
                        digest,
                    );
                    received += 1;
                }
                DistEvent::Message(message) => {
                    assert!(
                        matches!(
                            &*message,
                            DistMessage::Link { from, to }
                                if from == barrier_from && to == &ids.local_wire
                        ),
                        "expected terminal inbound-monitor barrier, received {message:?}"
                    );
                    digest_bytes(digest, &[9]);
                    digest_pid(digest, barrier_from);
                    digest_pid(digest, &ids.local_wire);
                    barrier_seen = true;
                }
                DistEvent::Tick => {}
                other => panic!("unexpected monitor-exit event: {other:?}"),
            }
        }
    }
    assert_eq!(received, responses.len(), "exact monitor-exit frame count");
}

async fn run_inbound_monitor_workload(
    workload: InboundMonitorWorkload,
    population: usize,
    rounds: u32,
) {
    assert!(
        population <= MAX_INBOUND_MONITORS,
        "population must be in 0..={MAX_INBOUND_MONITORS}"
    );
    assert!(
        rounds > 0 && rounds <= MAX_MONITOR_COHORTS,
        "cohorts must be in 1..={MAX_MONITOR_COHORTS}"
    );
    assert!(
        population.saturating_mul(rounds as usize) <= MAX_MONITOR_OPERATIONS,
        "population times cohorts must be at most {MAX_MONITOR_OPERATIONS}"
    );
    if !matches!(workload, InboundMonitorWorkload::SteadyNameBindThenExit) {
        assert_eq!(rounds, 1, "only the steady mode accepts multiple cohorts");
    }
    if matches!(workload, InboundMonitorWorkload::DuplicateNameReply) {
        assert!(population > 0, "duplicate monitor workload needs one row");
    }
    if matches!(workload, InboundMonitorWorkload::PidDemonitorThenExit) {
        assert!(population > 0, "PID demonitor workload needs one row");
    }
    if matches!(workload, InboundMonitorWorkload::SteadyNameBindThenExit) {
        assert!(population > 0, "steady monitor workload needs one row");
    }

    let (mut sender, mut receiver, ids) = connected_peers().await;
    let mut context = inbound_monitor_context(&mut receiver);
    let name = Atom::known("selected_inbound_worker");
    let monitor_target = if workload.is_pid_target() {
        MonitorTarget::Pid(context.target.to_erly())
    } else {
        MonitorTarget::Name(name.clone())
    };
    let mut digest = 0xcbf2_9ce4_8422_2325;
    let mut total_admitted = 0usize;
    let mut total_bound = 0usize;
    let mut total_demonitored = 0usize;
    let mut total_completed = 0usize;

    for round in 0..rounds {
        let fixture = admit_inbound_monitors(
            &mut sender,
            &mut receiver,
            &ids,
            &mut context,
            population,
            matches!(workload, InboundMonitorWorkload::DuplicateNameReply),
            workload.is_pid_target(),
        )
        .await;
        total_admitted += fixture.records.len();
        if rounds == 1 {
            digest = fixture.digest;
        } else {
            digest_u32(&mut digest, round);
            digest_bytes(&mut digest, &fixture.digest.to_be_bytes());
        }

        let reason = match workload {
            InboundMonitorWorkload::BindThenExit
            | InboundMonitorWorkload::PidDemonitorThenExit
            | InboundMonitorWorkload::SteadyNameBindThenExit => Atom::known("normal"),
            InboundMonitorWorkload::MissingNameReply
            | InboundMonitorWorkload::DuplicateNameReply => Atom::known("noproc"),
        };
        let reason = EtfTerm::Atom(reason);

        let responses = match workload {
            InboundMonitorWorkload::BindThenExit
            | InboundMonitorWorkload::SteadyNameBindThenExit => {
                if fixture.records.is_empty() {
                    let missing = ErlRef::new(ids.local_wire.node().clone(), 1, &[u32::MAX])
                        .expect("valid absent monitor ref");
                    assert!(
                        !receiver.bind_inbound_name_monitor(&missing, context.target.clone()),
                        "an empty table does not bind an absent name monitor"
                    );
                }
                for (reference, _) in &fixture.records {
                    assert!(
                        receiver.bind_inbound_name_monitor(reference, context.target.clone()),
                        "the scheduler-selected name ref binds through PeerConnection"
                    );
                }
                total_bound += fixture.records.len();
                receiver
                    .notify_local_exit(&context.target, &reason, None)
                    .await
                    .expect("notify bound monitor owners on local exit");
                assert!(
                    receiver.dist_monitors.is_empty(),
                    "local exit retires bound rows"
                );
                fixture.records.clone()
            }
            InboundMonitorWorkload::PidDemonitorThenExit => {
                let removed_index = fixture.records.len() / 2;
                let (reference, watcher) = &fixture.records[removed_index];
                demonitor_inbound_monitor(
                    &mut sender,
                    &mut receiver,
                    &mut context,
                    reference,
                    watcher,
                    population - 1,
                )
                .await;
                total_demonitored += 1;
                digest_bytes(&mut digest, &[0xd]);
                digest_ref(&mut digest, reference);
                let responses: Vec<_> = fixture
                    .records
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| *index != removed_index)
                    .map(|(_, record)| record.clone())
                    .collect();
                receiver
                    .notify_local_exit(&context.target, &reason, None)
                    .await
                    .expect("exit the remaining PID-monitored target");
                assert!(
                    receiver.dist_monitors.is_empty(),
                    "local exit retires remaining PID monitor rows"
                );
                responses
            }
            InboundMonitorWorkload::MissingNameReply => {
                for (reference, _) in &fixture.records {
                    assert!(
                        receiver
                            .send_queued_monitor_noproc(&DreamRef::external(reference.clone()))
                            .await
                            .expect("send queued name noproc reply"),
                        "the queued monitor ref is removed exactly once"
                    );
                }
                assert!(
                    receiver.dist_monitors.is_empty(),
                    "noproc replies retire rows"
                );
                fixture.records.clone()
            }
            InboundMonitorWorkload::DuplicateNameReply => {
                let mut remaining = fixture.records.clone();
                let mut responses = Vec::with_capacity(remaining.len());
                while !remaining.is_empty() {
                    let (reference, watcher) = remaining.swap_remove(0);
                    assert!(
                        receiver
                            .send_queued_monitor_noproc(&DreamRef::external(reference.clone()))
                            .await
                            .expect("send queued duplicate name noproc reply"),
                        "each appended duplicate is removed once"
                    );
                    responses.push((reference, watcher));
                }
                assert!(
                    receiver.dist_monitors.is_empty(),
                    "duplicate replies retire all rows"
                );
                responses
            }
        };

        total_completed += responses.len();
        let barrier_target = DreamPid::external(ids.local_wire.clone());
        receiver
            .send_link(&context.target, &barrier_target)
            .await
            .expect("send final monitor workload barrier");
        flush_pending(&mut receiver, Instant::now() + WORKLOAD_DEADLINE).await;
        receiver.dist_links.remove_local(&context.target);
        assert!(receiver.dist_links.is_empty(), "barrier link is retired");
        receive_monitor_exits(
            &mut sender,
            &ids,
            &context.target.to_erly(),
            &responses,
            &monitor_target,
            &reason,
            &mut digest,
        )
        .await;
        assert!(
            receiver.dist_monitors.is_empty(),
            "cohort leaves no receiver rows"
        );
        assert!(
            sender.local_monitors.len() <= population,
            "reused refs keep sender-side bookkeeping bounded across cohorts"
        );
    }

    if matches!(workload, InboundMonitorWorkload::SteadyNameBindThenExit) {
        println!(
            "row={} population={} rounds={} admitted={} bound={} completed={}",
            workload.label(),
            population,
            rounds,
            total_admitted,
            total_bound,
            total_completed
        );
        println!(
            "work_digest=inbound-monitor-{}-{population}-{rounds}-{digest:016x}",
            workload.label()
        );
    } else if matches!(workload, InboundMonitorWorkload::PidDemonitorThenExit) {
        println!(
            "row={} population={} admitted={} demonitored={} completed={}",
            workload.label(),
            population,
            total_admitted,
            total_demonitored,
            total_completed
        );
        println!(
            "work_digest=inbound-monitor-{}-{population}-{digest:016x}",
            workload.label()
        );
    } else {
        println!(
            "row={} population={} admitted={} bound={} completed={}",
            workload.label(),
            population,
            total_admitted,
            total_bound,
            total_completed
        );
        println!(
            "work_digest=inbound-monitor-{}-{population}-{digest:016x}",
            workload.label()
        );
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let mut args = std::env::args().skip(1);
    let first = args.next().unwrap_or_else(|| "scalar".to_owned());
    let monitor_workload = match first.as_str() {
        "monitor-bind-exit" => Some(InboundMonitorWorkload::BindThenExit),
        "monitor-noproc" => Some(InboundMonitorWorkload::MissingNameReply),
        "monitor-duplicate-noproc" => Some(InboundMonitorWorkload::DuplicateNameReply),
        "monitor-pid-demonitor-exit" => Some(InboundMonitorWorkload::PidDemonitorThenExit),
        "monitor-steady-bind-exit" => Some(InboundMonitorWorkload::SteadyNameBindThenExit),
        _ => None,
    };
    if let Some(workload) = monitor_workload {
        let population = args
            .next()
            .map(|value| {
                value
                    .parse::<usize>()
                    .expect("monitor population is an integer")
            })
            .expect("monitor workloads require a population argument");
        let rounds = args
            .next()
            .map(|value| value.parse::<u32>().expect("cohort count is an integer"))
            .unwrap_or(1);
        assert!(
            args.next().is_none(),
            "unexpected inbound-monitor arguments"
        );
        run_inbound_monitor_workload(workload, population, rounds).await;
        return;
    }

    let row = Row::parse(&first);
    let rounds = args
        .next()
        .map(|value| value.parse::<u32>().expect("round count is an integer"))
        .unwrap_or(DEFAULT_ROUNDS);
    assert!(
        rounds > 0 && rounds <= MAX_ROUNDS,
        "rounds must be in 1..={MAX_ROUNDS}"
    );
    assert!(args.next().is_none(), "unexpected benchmark arguments");

    let (mut sender, receiver, ids) = connected_peers().await;
    let expected_reasons = (0..rounds).map(|round| row.reason(round)).collect();
    let receiver_task = tokio::spawn(verify_wire(receiver, rounds, ids.clone(), expected_reasons));

    let started = Instant::now();
    let deadline = started + WORKLOAD_DEADLINE;
    for round in 0..rounds {
        insert_relationships(&mut sender, &ids);
        let reason = row.reason(round);
        sender
            .notify_local_exit(&ids.local, &reason, Some(&ids.trace_token))
            .await
            .expect("notify every recorded link and monitor");
        assert!(
            sender.dist_links.is_empty(),
            "successful exit retires links"
        );
        assert!(
            sender.dist_monitors.is_empty(),
            "successful exit retires monitors"
        );
        flush_pending(&mut sender, deadline).await;
        tokio::task::yield_now().await;
    }

    sender
        .send_link(&ids.local, &ids.barrier)
        .await
        .expect("send terminal wire barrier after the fanout");
    flush_pending(&mut sender, deadline).await;
    sender.dist_links.remove_local(&ids.local);

    let (received, digest) = receiver_task.await.expect("receiver task completed");
    let elapsed = started.elapsed();
    let expected = rounds as usize * (LINK_COUNT + MONITOR_COUNT);
    assert_eq!(received, expected, "all fanout frames were validated");
    println!(
        "row={} rounds={rounds} links={LINK_COUNT} monitors={MONITOR_COUNT} frames={received} elapsed_ms={:.3}",
        row.label(),
        elapsed.as_secs_f64() * 1000.0
    );
    println!(
        "work_digest=exit-fanout-{}-{rounds}-{digest:016x}",
        row.label()
    );
}

//! Two-node distributed-spawn `[link]` / `[monitor]` differential acceptance.
//!
//! # The gap this closes
//!
//! `spawn_request(Node, M, F, A, [link])` and `[monitor]` are feature-complete
//! on both the single-peer `route_events` path and the live-daemon
//! drain -> `send_spawn_reply` path. Several chunks could only unit-test at the
//! drain / router boundary (e.g. `dreamvm-node`'s `daemon_spawn_reply_monitor`
//! *manually* calls `send_spawn_reply`; `dreamvm-distribution`'s
//! `spawn_request_round_trip` drives a real inbound request but with **no
//! options**, so it never exercises link-exit / monitor-DOWN propagation back to
//! the requester). They routed a "2-node daemon differential verification" gap
//! to backlog.
//!
//! This test closes it end to end, over a REAL wire:
//!
//! 1. A genuine erly initiator (peer node B) dials a real `DreamNode` (node A)
//!    and completes the dist handshake (`DFLAG_SPAWN` advertised).
//! 2. B sends a real `DOP_SPAWN_REQUEST` with `[link]` (then, in the second
//!    test, `[monitor]`) addressed to an MFA on A.
//! 3. A drains the inbound request through its actual `poll_all` ->
//!    `DistInbox` path and replies through the genuine daemon sequence
//!    (`apply_dist_spawn_request` -> `send_spawn_reply`), which spawns the child
//!    on A, records the reverse link / monitor on the peer connection, and emits
//!    `DOP_SPAWN_REPLY` with the correct flag bit set.
//! 4. B reads the reply off the wire and asserts the flag bit (link / monitor).
//! 5. A kills the child (`exit_local_process`); the recorded reverse link /
//!    monitor drives a `DOP_EXIT` / `DOP_MONITOR_P_EXIT` back to B.
//! 6. B observes that signal on the wire and asserts the OTP-faithful shape.
//!
//! The erly peer IS the differential oracle (ADR 0008): it speaks the same wire
//! protocol C BEAM speaks, so a divergence in DREAM's reply flags or reverse
//! signal would be caught here against a real reference codec.
//!
//! # Direction scoped
//!
//! This verifies the **peer-initiates-into-DREAM** direction (DREAM as the
//! spawn target / child host). The reverse direction (DREAM as the
//! spawn_request *initiator* over real dist) cannot be expressed here as a true
//! two-node wire test: the erly `DistConnection` exposes no public surface to
//! *accept* an inbound `DOP_SPAWN_REQUEST` and run a child + reverse-signal
//! state machine -- only DREAM and C BEAM implement the target side. That
//! direction stays covered by the single-peer `route_events` outbound unit path
//! plus `dreamvm-cli`'s daemon flush; it is routed to backlog (see the
//! distribution 2-node verification follow-up) for a real DREAM-to-DREAM
//! daemon harness once the acceptance suite gains a second live DREAM daemon
//! with a control-plane to drive `spawn_request` from inside.
//!
//! # OTP reference
//!
//! - `dist.h:185-186`: `ERTS_DIST_SPAWN_FLAG_LINK = (1<<0)`,
//!   `ERTS_DIST_SPAWN_FLAG_MONITOR = (1<<1)` -- the reply flag bits.
//! - `erl_process.c:13065`: a `[link]` spawn inserts a `ERTS_LNK_TYPE_DIST_PROC`
//!   link between the requester and the new child; the child's death sends
//!   `DOP_EXIT` `{3, Child, Requester, Reason}` back to the requester
//!   (`erts_proc_exit_handle_link`).
//! - `erl_process.c:13073-13077`: a `[monitor]` spawn inserts a
//!   `ERTS_MON_TYPE_DIST_PROC` monitor keyed on the **spawn ref**; the child's
//!   death sends `DOP_MONITOR_P_EXIT` `{21, Child, Requester, Ref, Reason}` back
//!   (`erts_proc_sig_send_dist_monitor_down`).
//!
//! # Gating
//!
//! NOT `#![cfg(acceptance)]`: like `multi_peer_remote_monitor.rs` and
//! `tls_mesh.rs`, this runs under the default `cargo test` but self-skips green
//! when `epmd` (and the pinned OTP toolchain it needs) is absent. It binds a
//! private `epmd` on an ephemeral port and exercises real dist sockets in
//! process -- no OS daemon binary required.
//!
//! Run:
//!   cargo test -p dreamvm-acceptance --test dist_spawn_link_monitor \
//!     -- --test-threads=1

mod harness;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::apply_events_to_table;
use dreamvm_node::DreamNode;
use dreamvm_process::{DistSpawnOutcome, ExitReason, PendingDistSpawnReply, ProcessTable};
use dreamvm_resources::{DistEvent, DistInbox, DistInboxReceiver, DistInboxSender};
use erly_erldist::{MonitorTarget, SpawnOption, SpawnResult};
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DistConnection, DistEvent as WireEvent, DistMessage, connect,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::{NodeName, Pid as ErlPid, Ref as ErlRef};

use dreamvm_test_epmd::initiator_identity;
use harness::{EpmdGuard, epmd_available};

const COOKIE: &str = "distspawnlinkmon";

// ---------------------------------------------------------------------------
// Harness: a real DreamNode (the spawn target) + a real erly initiator peer.
// ---------------------------------------------------------------------------

/// The DREAM side of the two-node setup: a live `DreamNode` plus the process
/// table it spawns children into and the dist inbox `poll_all` routes into.
struct TargetNode {
    node: DreamNode,
    proc_table: ProcessTable,
    atoms: Arc<AtomTable>,
    dist_tx: DistInboxSender,
    dist_rx: DistInboxReceiver,
}

impl TargetNode {
    /// Accept ONE inbound erly initiator into the DREAM pool, returning the
    /// target node and the initiator's own connection (so the test can drive
    /// real wire messages and read DREAM's replies off it).
    ///
    /// Mirrors the off-tick accept pattern the daemon drives in
    /// `dreamvm-node`'s `daemon_spawn_reply_monitor`: detach the acceptor,
    /// run the handshake on a task while the initiator dials, then fold the
    /// peer in via `register_inbound_peer`.
    async fn accept_one_initiator(
        node_name: &str,
        peer_node: &str,
        epmd_addr: SocketAddr,
    ) -> (Self, DistConnection) {
        let atoms = Arc::new(AtomTable::default());
        let proc_table = ProcessTable::new(Arc::clone(&atoms));

        let mut node = DreamNode::with_epmd(node_name, COOKIE, Arc::clone(&atoms), epmd_addr)
            .expect("valid node name")
            .with_visibility(true);
        node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await
            .expect("target node must listen + register with EPMD");

        let acceptor = node
            .detach_acceptor()
            .expect("acceptor present after listen");

        let peer_owned = peer_node.to_string();
        let target_owned = node_name.to_string();
        let conn_task = tokio::spawn(async move {
            let id = initiator_identity(&peer_owned);
            let peer = NodeName::parse(&target_owned).unwrap();
            let opts = ConnectOptions {
                epmd_address: epmd_addr,
                ..ConnectOptions::default()
            };
            connect(&id, &peer, COOKIE, &opts)
                .await
                .expect("initiator handshake must complete")
        });

        let (acceptor, accept_result) = acceptor.accept().await;
        node.reattach_acceptor(acceptor);
        let (peer_name, peer_conn) = accept_result.expect("accept must succeed");
        node.register_inbound_peer(peer_name, peer_conn)
            .await
            .expect("register_inbound_peer must succeed");

        let initiator_conn = conn_task.await.expect("initiator task must not panic");
        let (dist_tx, dist_rx) = DistInbox::new();
        (
            Self {
                node,
                proc_table,
                atoms,
                dist_tx,
                dist_rx,
            },
            initiator_conn,
        )
    }

    /// Poll the dist pool until at least one inbound `DistEvent::SpawnRequest`
    /// is routed into the inbox, then drain it and reply exactly as the live
    /// daemon does: spawn the child via `apply_dist_spawn_request`, then
    /// `send_spawn_reply` (which records the reverse link / monitor on the peer
    /// connection and sets the reply flag bits). Returns the spawned child pid.
    ///
    /// This reproduces the genuine daemon drain -> flush sequence
    /// (`dreamvm-cli`'s `flush_pending_dist_spawn_req_replies`) without a full
    /// `Scheduler` -- the inbound `DistEvent::SpawnRequest` carries the
    /// wire-decoded `link` / `monitor` Opts, and `send_spawn_reply` is the same
    /// node method the daemon calls.
    async fn drain_one_spawn_request_and_reply(&mut self) -> ErlPid {
        for _ in 0..200 {
            let _ = self.node.poll_all(&self.dist_tx).await;
            let events = self.dist_rx.drain();

            // Non-spawn events (e.g. nothing yet) just get re-applied so the
            // table stays consistent; the spawn request is the one we act on.
            let mut child: Option<ErlPid> = None;
            let mut other: Vec<DistEvent> = Vec::new();
            for event in events {
                match event {
                    DistEvent::SpawnRequest {
                        request_id,
                        from,
                        group_leader,
                        module,
                        function,
                        args,
                        link,
                        monitor,
                        ..
                    } => {
                        child = Some(
                            self.apply_and_reply(
                                request_id,
                                from,
                                group_leader,
                                &module,
                                &function,
                                args,
                                link,
                                monitor,
                            )
                            .await,
                        );
                    }
                    other_event => other.push(other_event),
                }
            }
            if !other.is_empty() {
                apply_events_to_table(other, &mut self.proc_table, &self.atoms);
            }
            if let Some(pid) = child {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no inbound DOP_SPAWN_REQUEST was routed within the budget");
    }

    /// The daemon's drain-arm body: spawn the child locally, build the
    /// `PendingDistSpawnReply`, then flush it via `DreamNode::send_spawn_reply`.
    #[allow(clippy::too_many_arguments)]
    async fn apply_and_reply(
        &mut self,
        request_id: dreamvm_term::Ref,
        from: dreamvm_term::Pid,
        group_leader: dreamvm_term::Pid,
        module: &str,
        function: &str,
        args: dreamvm_term::Term,
        link: bool,
        monitor: bool,
    ) -> ErlPid {
        let from_inner = from.inner().clone();
        let request_ref = request_id.inner().clone();
        let peer_node = from_inner.node().as_str().to_string();

        let module_idx = self.atoms.intern(module).expect("intern module");
        let func_idx = self.atoms.intern(function).expect("intern function");

        // Collect the ETF-derived arg list (already a DREAM Term proper list).
        let spawn_args = collect_list_terms(&args);

        let reply = match self.proc_table.apply_dist_spawn_request(
            &from_inner,
            &request_ref,
            group_leader.into_inner(),
            module_idx,
            func_idx,
            spawn_args,
            link,
            monitor,
        ) {
            DistSpawnOutcome::Spawned {
                child,
                link_setup,
                monitor_setup,
            } => PendingDistSpawnReply {
                peer_node,
                to: from_inner,
                request_id: request_ref.clone(),
                result: Some(child),
                error_reason: String::new(),
                link_setup,
                monitor_setup,
            },
            DistSpawnOutcome::Failed => panic!("spawn must succeed for a valid MFA request"),
        };

        let child = reply.result.clone().expect("Spawned reply carries a child");

        // The exact call the daemon's flush_pending_dist_spawn_req_replies makes.
        // This records the reverse link / monitor on the peer connection and
        // sends DOP_SPAWN_REPLY with the link / monitor flag bits.
        let sent = self
            .node
            .send_spawn_reply(
                &reply.peer_node,
                &reply.to,
                reply.request_id,
                reply.result,
                &reply.error_reason,
                reply.link_setup,
                reply.monitor_setup,
            )
            .await
            .expect("send_spawn_reply must not error");
        assert!(sent, "peer is connected; the spawn reply must be sent");

        child
    }

    /// Tear down the node's connections + listener.
    async fn teardown(&mut self) {
        for peer in self.node.nodes_connected() {
            self.node.disconnect(&peer).await;
        }
        self.node.stop_listening();
    }
}

/// Flatten a DREAM `Term` proper list into a `Vec<Term>` (a small local copy of
/// the scheduler's `collect_list_terms`; an empty / improper tail terminates).
fn collect_list_terms(term: &dreamvm_term::Term) -> Vec<dreamvm_term::Term> {
    use dreamvm_term::ReprView;
    let mut out = Vec::new();
    let mut cur = term;
    while let ReprView::Cons(pair_h, pair_t) = cur.view() {
        out.push(pair_h.clone());
        cur = pair_t;
    }
    out
}

/// Build a spawn correlation ref on `peer_node` (what the initiator mints).
fn spawn_ref(peer_node: &str, id: &[u32]) -> ErlRef {
    ErlRef::new(
        erly_symbols::Atom::from_utf8(peer_node.as_bytes()).expect("valid node atom"),
        0,
        id,
    )
    .expect("valid ref")
}

/// Poll the initiator connection for a `SpawnReply` matching `request_ref`,
/// returning its `(link_setup, monitor_setup)` flags and the spawned child pid.
/// Panics if none arrives in the budget.
async fn await_spawn_reply(
    conn: &mut DistConnection,
    request_ref: &ErlRef,
) -> (bool, bool, ErlPid) {
    for _ in 0..100 {
        if let Ok(events) = conn.poll_with_timeout(Duration::from_millis(20)).await {
            for event in events {
                if let WireEvent::Message(msg) = event
                    && let DistMessage::SpawnReply {
                        request_id,
                        flags,
                        result,
                        ..
                    } = *msg
                    && &request_id == request_ref
                {
                    let child = match result {
                        SpawnResult::Spawned(pid) => pid,
                        other => {
                            panic!("spawn reply must carry a Spawned pid, got {other:?}")
                        }
                    };
                    return (flags.link_setup, flags.monitor_setup, child);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("initiator never received a SPAWN_REPLY for the request ref");
}

// ---------------------------------------------------------------------------
// Test 1: spawn_request(Node, M, F, A, [link]) -- child exit propagates EXIT.
// ---------------------------------------------------------------------------

/// A `[link]` distributed spawn into DREAM, then killing the child, delivers a
/// `DOP_EXIT` back to the remote requester.
///
/// OTP: a successful `[link]` spawn links requester <-> child
/// (`erl_process.c:13065`); the child's death sends `{DOP_EXIT, Child,
/// Requester, Reason}` to the requester's node (`erts_proc_exit_handle_link`).
/// The erly peer decodes that into `DistMessage::Exit { from, to, reason, .. }`.
#[tokio::test(flavor = "multi_thread")]
async fn spawn_request_link_into_dream_then_child_exit_delivers_exit() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");

    let target_name = "dream_dsl@127.0.0.1";
    let peer_node = "peer_dsl@127.0.0.1";
    let (mut target, mut initiator) =
        TargetNode::accept_one_initiator(target_name, peer_node, epmd_addr).await;

    // The requester lives on the initiator's node; it gets the reverse EXIT.
    let requester = ErlPid::new(peer_node.parse().unwrap(), 100, 0, 0);
    let request_ref = spawn_ref(peer_node, &[1, 0, 0]);

    // B sends a real DOP_SPAWN_REQUEST with the [link] option over the wire.
    initiator
        .send(DistMessage::SpawnRequest {
            request_id: request_ref.clone(),
            from: requester.clone(),
            group_leader: requester.clone(),
            module: erly_symbols::Atom::from_utf8(b"erlang").expect("static"),
            function: erly_symbols::Atom::from_utf8(b"node").expect("static"),
            arity: 0,
            arg_list: EtfTerm::Nil,
            options: vec![SpawnOption::Link],
            trace_token: None,
        })
        .await
        .expect("SPAWN_REQUEST [link] must flush");

    // A drains the inbound request and replies through the daemon sequence.
    let child = target.drain_one_spawn_request_and_reply().await;

    // B reads the reply: the link flag bit must be set, monitor clear.
    let (link_flag, monitor_flag, reply_child) =
        await_spawn_reply(&mut initiator, &request_ref).await;
    assert!(
        link_flag,
        "[link] spawn reply must set ERTS_DIST_SPAWN_FLAG_LINK (bit 0)"
    );
    assert!(
        !monitor_flag,
        "[link]-only spawn reply must leave the monitor bit clear"
    );
    assert_eq!(
        reply_child.serial(),
        child.serial(),
        "the reply pid must be the child A actually spawned"
    );

    // A kills the child. The recorded reverse dist_link drives DOP_EXIT to B.
    target
        .node
        .exit_local_process(&child, ExitReason::Kill, &mut target.proc_table)
        .await
        .expect("exit_local_process must not error");

    // B observes the reverse DOP_EXIT on the wire (the differential oracle).
    let saw_exit = await_wire_exit(&mut initiator, &requester).await;
    assert!(
        saw_exit,
        "killing a [link]-spawned child must deliver a DOP_EXIT back to the \
         remote requester (proves send_spawn_reply recorded the reverse link)"
    );

    target.teardown().await;
    let _ = initiator.close().await;
}

/// Poll the initiator for a `DistMessage::Exit` addressed to `to`. Returns true
/// if seen within the budget.
async fn await_wire_exit(conn: &mut DistConnection, to: &ErlPid) -> bool {
    for _ in 0..100 {
        if let Ok(events) = conn.poll_with_timeout(Duration::from_millis(20)).await {
            for event in events {
                if let WireEvent::Message(msg) = event
                    && let DistMessage::Exit { to: exit_to, .. } = *msg
                    && &exit_to == to
                {
                    return true;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

// ---------------------------------------------------------------------------
// Test 2: spawn_request(Node, M, F, A, [monitor]) -- child exit propagates DOWN.
// ---------------------------------------------------------------------------

/// A `[monitor]` distributed spawn into DREAM, then killing the child, delivers
/// a `DOP_MONITOR_P_EXIT` (keyed on the spawn ref) back to the requester.
///
/// OTP: a `[monitor]` spawn inserts a `ERTS_MON_TYPE_DIST_PROC` monitor keyed on
/// the spawn ref (`erl_process.c:13073-13077`); the child's death sends
/// `{DOP_MONITOR_P_EXIT, Child, Requester, Ref, Reason}` to the requester
/// (`erts_proc_sig_send_dist_monitor_down`). The erly peer decodes it into
/// `DistMessage::MonitorPExit { from, to, ref_, reason }` -- the wire-level
/// shape that `erlang:monitor` / `spawn_opt(.., [monitor])` resolves to a
/// `{'DOWN', Ref, process, Child, Reason}` mailbox message.
#[tokio::test(flavor = "multi_thread")]
async fn spawn_request_monitor_into_dream_then_child_exit_delivers_down() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");

    let target_name = "dream_dsm2@127.0.0.1";
    let peer_node = "peer_dsm2@127.0.0.1";
    let (mut target, mut initiator) =
        TargetNode::accept_one_initiator(target_name, peer_node, epmd_addr).await;

    let requester = ErlPid::new(peer_node.parse().unwrap(), 101, 0, 0);
    let request_ref = spawn_ref(peer_node, &[2, 0, 0]);

    // B sends a real DOP_SPAWN_REQUEST with the [monitor] option over the wire.
    initiator
        .send(DistMessage::SpawnRequest {
            request_id: request_ref.clone(),
            from: requester.clone(),
            group_leader: requester.clone(),
            module: erly_symbols::Atom::from_utf8(b"erlang").expect("static"),
            function: erly_symbols::Atom::from_utf8(b"node").expect("static"),
            arity: 0,
            arg_list: EtfTerm::Nil,
            options: vec![SpawnOption::Monitor],
            trace_token: None,
        })
        .await
        .expect("SPAWN_REQUEST [monitor] must flush");

    let child = target.drain_one_spawn_request_and_reply().await;

    // B reads the reply: the monitor flag bit must be set, link clear. The
    // monitor "ref" the requester correlates the eventual DOWN on is the spawn
    // ref itself (OTP keys ERTS_MON_TYPE_DIST_PROC on the spawn ref).
    let (link_flag, monitor_flag, reply_child) =
        await_spawn_reply(&mut initiator, &request_ref).await;
    assert!(
        monitor_flag,
        "[monitor] spawn reply must set ERTS_DIST_SPAWN_FLAG_MONITOR (bit 1)"
    );
    assert!(
        !link_flag,
        "[monitor]-only spawn reply must leave the link bit clear"
    );
    assert_eq!(
        reply_child.serial(),
        child.serial(),
        "the reply pid must be the child A actually spawned"
    );

    // A kills the child. The recorded reverse dist_monitor drives a
    // DOP_MONITOR_P_EXIT (keyed on the spawn ref) back to B.
    target
        .node
        .exit_local_process(&child, ExitReason::Kill, &mut target.proc_table)
        .await
        .expect("exit_local_process must not error");

    // B observes the reverse DOP_MONITOR_P_EXIT on the wire, keyed on the spawn
    // ref -- the differential oracle for the {'DOWN', Ref, process, Child, _}
    // mailbox message a real requester would receive.
    let saw_down = await_wire_monitor_p_exit(&mut initiator, &request_ref, &requester).await;
    assert!(
        saw_down,
        "killing a [monitor]-spawned child must deliver a DOP_MONITOR_P_EXIT \
         (keyed on the spawn ref) back to the remote requester (proves \
         send_spawn_reply recorded the reverse monitor in dist_monitors)"
    );

    target.teardown().await;
    let _ = initiator.close().await;
}

/// Poll the initiator for a `DistMessage::MonitorPExit` whose ref matches the
/// spawn ref and whose `to` is the requester. The `from` carried on the wire is
/// the dying child resolved to the node's `(node, creation)` at encode time, so
/// we correlate on the stable monitor ref (exactly the key OTP uses) and assert
/// only that `from` is a pid.
async fn await_wire_monitor_p_exit(conn: &mut DistConnection, ref_: &ErlRef, to: &ErlPid) -> bool {
    for _ in 0..100 {
        if let Ok(events) = conn.poll_with_timeout(Duration::from_millis(20)).await {
            for event in events {
                if let WireEvent::Message(msg) = event
                    && let DistMessage::MonitorPExit {
                        from,
                        to: down_to,
                        ref_: r,
                        ..
                    } = *msg
                    && &r == ref_
                {
                    assert_eq!(
                        &down_to, to,
                        "MONITOR_P_EXIT must be addressed to the requester"
                    );
                    assert!(
                        matches!(from, MonitorTarget::Pid(_)),
                        "MONITOR_P_EXIT from must be the (resolved) child pid; got {from:?}"
                    );
                    return true;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

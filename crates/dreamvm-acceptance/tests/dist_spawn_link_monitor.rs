//! Two-node distributed-spawn `[link]` / `[monitor]` differential acceptance.
//!
//! A genuine erly initiator sends DOP_SPAWN_REQUEST over a real distribution
//! connection. The target scheduler admits the child and its relationships,
//! and the node owner flushes the exact reply. The child executes the committed
//! waiting_suspend:watched/0 receive fixture. Its selected terminal close then
//! produces the reverse EXIT or MONITOR_P_EXIT on the same connection.
//!
//! The wire assertions retain the request reference, child PID and exact
//! link/monitor flag bits. The erly peer supplies the reference wire codec.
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
use dreamvm_bif_erlang::BifTable;
use dreamvm_node::DreamNode;
use dreamvm_process::ExitReason;
use dreamvm_sched::Scheduler;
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
/// scheduler that admits inbound spawn requests and closes their children.
struct TargetNode {
    node: DreamNode,
    scheduler: Scheduler,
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
    ///
    /// # Load-flake hardening (#182)
    ///
    /// This is one of ~675 test binaries; a full-workspace `cargo test` runs it
    /// on a CPU-starved, port/EPMD-contended box. The two-node bring-up -- an
    /// ephemeral listen + `ALIVE2` EPMD register on the DREAM side, an EPMD
    /// `port_please` resolve + TCP connect + dist handshake on the initiator side
    /// -- can transiently fail *fast*: the shared private `epmd` (a single-thread
    /// C process) may reset a `port_please` query, or a handshake read/write may
    /// hit a connection reset while every scheduler is saturated. That surfaced
    /// once in a 675-binary run as a ~0.04s fast-fail -- an `.expect()` on the
    /// single-shot handshake (`accept must succeed` / `initiator handshake must
    /// complete`), NOT a poll-loop timeout (the `await_*` loops below carry
    /// multi-second budgets, so a real EXIT-delivery timeout would report seconds,
    /// not 0.04s). It passes 3/3 isolated on a quiet box; the busy_dist / dist-pid
    /// / alias changes all validated it green -- a boot-race, not a regression.
    ///
    /// So a transient transport `Err` on bring-up is retried with a *fresh* node
    /// pair on a scaled-up backoff, NOT masked (same class the `mnesia_dist`
    /// prober + iex/mix SIGTERM probes were de-flaked for): the handshake either
    /// completes or the whole test still aborts loud after the budget. Nothing
    /// about the EXIT-delivery assertion the caller makes is weakened -- only an
    /// unreachable bring-up is retried, never a wrong result. Genuine invariant
    /// violations (bad node name, missing acceptor) still panic on the first try.
    async fn accept_one_initiator(
        node_name: &str,
        peer_node: &str,
        epmd_addr: SocketAddr,
    ) -> (Self, DistConnection) {
        // ~6 attempts over a scaled backoff (0.1s + 0.2s + ... = ~1.5s of retry
        // headroom) absorbs a handshake reset under contention while still
        // failing promptly when the bring-up is genuinely broken.
        const MAX_ATTEMPTS: u32 = 6;
        let mut last_err = String::new();
        for attempt in 1..=MAX_ATTEMPTS {
            match Self::try_accept_one_initiator(node_name, peer_node, epmd_addr).await {
                Ok(pair) => return pair,
                Err(e) => {
                    last_err = e;
                    if attempt < MAX_ATTEMPTS {
                        tokio::time::sleep(Duration::from_millis(100 * u64::from(attempt))).await;
                    }
                }
            }
        }
        panic!(
            "two-node bring-up ({peer_node} -> {node_name}) failed after {MAX_ATTEMPTS} \
             attempts -- NOT a transient dial/handshake stall (that clears on retry), so a \
             real listen / EPMD-register / handshake fault. last err: {last_err}"
        );
    }

    /// One bring-up attempt. Returns `Err` (not a panic) on a transient transport
    /// fault so [`accept_one_initiator`](Self::accept_one_initiator) can retry
    /// with a fresh node pair; the failed `node` drops here, releasing its
    /// ephemeral port and EPMD registration before the next attempt.
    async fn try_accept_one_initiator(
        node_name: &str,
        peer_node: &str,
        epmd_addr: SocketAddr,
    ) -> Result<(Self, DistConnection), String> {
        let scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let atoms = scheduler.arc_atom_table();
        scheduler.code_path_mut().add_pathz(
            dreamvm_test_fixtures::fixture_path("waiting_suspend")
                .parent()
                .expect("fixture directory")
                .to_path_buf(),
        );

        let mut node = DreamNode::with_epmd_in_domain(
            NodeName::parse(node_name).expect("valid node name"),
            COOKIE,
            Arc::clone(&atoms),
            epmd_addr,
            scheduler.vm_identity_domain().clone(),
            scheduler.port_id_generator(),
        )
        .expect("valid node name")
        .with_visibility(true);
        node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await
            .map_err(|e| format!("listen / EPMD register failed: {e:?}"))?;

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
            connect(&id, &peer, COOKIE, &opts).await
        });

        // Bound the accept so a dial that never reaches the acceptor (an
        // EPMD/TCP fault on the initiator side leaves no inbound connection)
        // becomes a retryable `Err` rather than an indefinite hang. 15s is well
        // clear of the 10s `handshake_timeout`, so a genuinely slow handshake
        // still completes; only a true no-show trips this.
        let (acceptor, accept_result) =
            match tokio::time::timeout(Duration::from_secs(15), acceptor.accept()).await {
                Ok(pair) => pair,
                Err(_) => {
                    conn_task.abort();
                    return Err("acceptor timed out waiting for the initiator dial".to_string());
                }
            };
        node.reattach_acceptor(acceptor)
            .expect("acceptor returns to its source node");

        // A transient dial/handshake `Err` on either side is the retryable case;
        // a task *panic* is a genuine invariant violation and still propagates.
        let initiator_conn = match conn_task.await.expect("initiator task must not panic") {
            Ok(conn) => conn,
            Err(e) => return Err(format!("initiator dial / handshake failed: {e:?}")),
        };
        let (peer_name, peer_conn) =
            accept_result.map_err(|e| format!("inbound accept / handshake failed: {e:?}"))?;
        node.register_inbound_peer(peer_name, peer_conn)
            .await
            .map_err(|e| format!("register_inbound_peer failed: {e:?}"))?;

        Ok((Self { node, scheduler }, initiator_conn))
    }

    /// Admit the actual inbound request and flush its selected reply.
    async fn drain_one_spawn_request_and_reply(&mut self, requester: &ErlPid) -> dreamvm_term::Pid {
        for _ in 0..200 {
            self.node
                .drive_scheduler_boot_once(&mut self.scheduler)
                .await
                .expect("distribution drive");
            for _ in 0..32 {
                let _ = self.scheduler.run_one();
            }
            // Autoload may also admit an internal coordinator. The request's
            // exact group leader distinguishes its child from that owner.
            let children: Vec<_> = self
                .scheduler
                .test_resident_pids()
                .into_iter()
                .filter(|pid| {
                    self.scheduler
                        .test_with_resident(pid, |process| {
                            process
                                .group_leader
                                .as_ref()
                                .is_some_and(|leader| leader.to_erly() == *requester)
                        })
                        .unwrap_or(false)
                })
                .collect();
            if !children.is_empty() {
                assert_eq!(children.len(), 1, "only the requested child is resident");
                let child = children.into_iter().next().unwrap();
                // The node owner flushes the exact admitted reply and relationships.
                self.node
                    .drive_scheduler_boot_once(&mut self.scheduler)
                    .await
                    .expect("spawn reply drive");
                return child;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no inbound DOP_SPAWN_REQUEST was routed within the budget");
    }

    async fn kill_child(&mut self, child: &dreamvm_term::Pid) {
        self.scheduler.terminate_process(child, ExitReason::Kill);
        for _ in 0..200 {
            let _ = self.scheduler.run_one();
            self.node
                .drive_scheduler_boot_once(&mut self.scheduler)
                .await
                .expect("child exit distribution drive");
            if !self.scheduler.test_contains_resident(child) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("spawned child did not physically retire within the budget");
    }

    /// Tear down the node's connections + listener.
    async fn teardown(&mut self) {
        for peer in self.node.nodes_connected() {
            self.node.disconnect(&peer).await;
        }
        self.node.stop_listening();
    }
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
    target: &mut TargetNode,
) -> (bool, bool, ErlPid) {
    for _ in 0..100 {
        target
            .node
            .drive_scheduler_boot_once(&mut target.scheduler)
            .await
            .expect("retained spawn reply publication");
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
/// `DOP_PAYLOAD_EXIT` back to the remote requester.
///
/// OTP: a successful `[link]` spawn links requester <-> child
/// (`erl_process.c:13065`); the child's death sends the link exit to the
/// requester's node (`erts_proc_exit_handle_link`). The peer negotiated
/// `DFLAG_EXIT_PAYLOAD` (part of `DFlags::default()`), so the wire op is
/// `DOP_PAYLOAD_EXIT` with the reason as a separate payload
/// (`erts_dsig_send_exit`, `dist.c:1776`); the erly peer decodes that into
/// `DistMessage::PayloadExit { from, to, reason, .. }`.
async fn spawn_request_link_into_dream_then_child_exit_delivers_exit_body() {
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
            module: erly_symbols::Atom::from_utf8(b"waiting_suspend").expect("static"),
            function: erly_symbols::Atom::from_utf8(b"watched").expect("static"),
            arity: 0,
            arg_list: EtfTerm::Nil,
            options: vec![SpawnOption::Link].into(),
            trace_token: None,
        })
        .await
        .expect("SPAWN_REQUEST [link] must flush");

    // A drains the inbound request and replies through the daemon sequence.
    let child = target.drain_one_spawn_request_and_reply(&requester).await;

    // B reads the reply: the link flag bit must be set, monitor clear.
    let (link_flag, monitor_flag, reply_child) =
        await_spawn_reply(&mut initiator, &request_ref, &mut target).await;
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
    target.kill_child(&child).await;

    // B observes the reverse DOP_EXIT on the wire (the differential oracle).
    let saw_exit = await_wire_exit(&mut initiator, &requester, &mut target).await;
    assert!(
        saw_exit,
        "killing a [link]-spawned child must deliver a DOP_EXIT back to the \
         remote requester (proves send_spawn_reply recorded the reverse link)"
    );

    target.teardown().await;
    let _ = initiator.close().await;
}

/// Poll the initiator for a `DistMessage::PayloadExit` addressed to `to`
/// (the peer negotiated `DFLAG_EXIT_PAYLOAD`). Returns true
/// if seen within the budget.
async fn await_wire_exit(conn: &mut DistConnection, to: &ErlPid, target: &mut TargetNode) -> bool {
    for _ in 0..100 {
        target
            .node
            .drive_scheduler_boot_once(&mut target.scheduler)
            .await
            .expect("retained terminal notification publication");
        if let Ok(events) = conn.poll_with_timeout(Duration::from_millis(20)).await {
            for event in events {
                if let WireEvent::Message(msg) = event
                    && let DistMessage::PayloadExit { to: exit_to, .. } = *msg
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
/// a `DOP_PAYLOAD_MONITOR_P_EXIT` (keyed on the spawn ref) back to the
/// requester.
///
/// OTP: a `[monitor]` spawn inserts a `ERTS_MON_TYPE_DIST_PROC` monitor keyed on
/// the spawn ref (`erl_process.c:13073-13077`); the child's death sends the
/// monitor-down to the requester (`erts_proc_sig_send_dist_monitor_down`). The
/// peer negotiated `DFLAG_EXIT_PAYLOAD` (part of `DFlags::default()`), so the
/// wire op is `DOP_PAYLOAD_MONITOR_P_EXIT` with the reason as a separate
/// payload (`erts_dsig_send_m_exit`, `dist.c:1510`). The erly peer decodes it
/// into `DistMessage::PayloadMonitorPExit { from, to, ref_, reason }` -- the
/// wire-level shape that `erlang:monitor` / `spawn_opt(.., [monitor])`
/// resolves to a `{'DOWN', Ref, process, Child, Reason}` mailbox message.
async fn spawn_request_monitor_into_dream_then_child_exit_delivers_down_body() {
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
            module: erly_symbols::Atom::from_utf8(b"waiting_suspend").expect("static"),
            function: erly_symbols::Atom::from_utf8(b"watched").expect("static"),
            arity: 0,
            arg_list: EtfTerm::Nil,
            options: vec![SpawnOption::Monitor].into(),
            trace_token: None,
        })
        .await
        .expect("SPAWN_REQUEST [monitor] must flush");

    let child = target.drain_one_spawn_request_and_reply(&requester).await;

    // B reads the reply: the monitor flag bit must be set, link clear. The
    // monitor "ref" the requester correlates the eventual DOWN on is the spawn
    // ref itself (OTP keys ERTS_MON_TYPE_DIST_PROC on the spawn ref).
    let (link_flag, monitor_flag, reply_child) =
        await_spawn_reply(&mut initiator, &request_ref, &mut target).await;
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
    target.kill_child(&child).await;

    // B observes the reverse DOP_MONITOR_P_EXIT on the wire, keyed on the spawn
    // ref -- the differential oracle for the {'DOWN', Ref, process, Child, _}
    // mailbox message a real requester would receive.
    let saw_down =
        await_wire_monitor_p_exit(&mut initiator, &request_ref, &requester, &mut target).await;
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
async fn await_wire_monitor_p_exit(
    conn: &mut DistConnection,
    ref_: &ErlRef,
    to: &ErlPid,
    target: &mut TargetNode,
) -> bool {
    for _ in 0..100 {
        target
            .node
            .drive_scheduler_boot_once(&mut target.scheduler)
            .await
            .expect("retained terminal notification publication");
        if let Ok(events) = conn.poll_with_timeout(Duration::from_millis(20)).await {
            for event in events {
                if let WireEvent::Message(msg) = event
                    && let DistMessage::PayloadMonitorPExit {
                        from,
                        to: down_to,
                        ref_: r,
                        ..
                    } = *msg
                    && &r == ref_
                {
                    assert_eq!(
                        &down_to, to,
                        "PAYLOAD_MONITOR_P_EXIT must be addressed to the requester"
                    );
                    assert!(
                        matches!(from, MonitorTarget::Pid(_)),
                        "PAYLOAD_MONITOR_P_EXIT from must be the (resolved) child pid; got {from:?}"
                    );
                    return true;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[test]
fn spawn_request_link_into_dream_then_child_exit_delivers_exit() {
    std::thread::Builder::new()
        .name("dist-spawn-monitor".to_owned())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test runtime")
                .block_on(spawn_request_link_into_dream_then_child_exit_delivers_exit_body())
        })
        .expect("production scheduler stack")
        .join()
        .expect("distributed spawn scenario");
}
#[test]
fn spawn_request_monitor_into_dream_then_child_exit_delivers_down() {
    std::thread::Builder::new()
        .name("dist-spawn-monitor".to_owned())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test runtime")
                .block_on(spawn_request_monitor_into_dream_then_child_exit_delivers_down_body())
        })
        .expect("production scheduler stack")
        .join()
        .expect("distributed spawn scenario");
}

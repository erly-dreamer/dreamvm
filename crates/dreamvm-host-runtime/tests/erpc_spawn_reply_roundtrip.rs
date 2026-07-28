//! ADR 0015 C9 proof: an inbound `erpc:execute_call/4` spawn request, fed
//! through the `SupervisedErpcHost` over the `NodeSubstrate` seam, is accepted
//! and the `SPAWN_REPLY` routes back to the REAL requester pid -- the exact
//! resolve-not-hang Decision 2b kills. The carrying peer deliberately differs
//! from the semantic requester so the test also proves transport authority is
//! never derived from a pid inside the request.
//!
//! The full seam against the REAL pieces, no mocks:
//!
//! - a real `dreamvm_sched::Scheduler` owning a real `ProcessTable` (so C2's
//!   `drain_host_ops` runs end-to-end, applying the widened
//!   `HostOp::SpawnReply { requester }` onto `pending_dist_spawn_req_replies`);
//! - the real erly `erly_erpc_host_tokio::ErpcHost` decoding the erpc MFA,
//!   allocating the work pid, dispatching the handler, and replying via the
//!   widened `reply_spawn_request(ref, requester, response)`;
//! - the real `dreamvm_node_substrate::DreamSubstrateTx`.
//!
//! The regression guard (the heart of Decision 2b): the queued
//! `PendingDistSpawnReply.to` is the requester pid the request carried -- NOT
//! the node-local sentinel `Pid::new(ref.node(), 0, 0, 0)` the C2-reserved seam
//! stood in. With the sentinel, the reply routes to a non-existent pid on the
//! requester's node and the requester's `receive {spawn_reply, Ref, ...}` hangs;
//! with the threaded requester it resolves. The test asserts `to == requester`
//! and `peer_node == carrying_peer`, which is exactly what makes the reply
//! return on the connection that admitted it.

#![cfg(feature = "beam")]

mod common;

use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{SubstrateWiring, SupervisedErpcHost};
use dreamvm_process::SpawnOpts;
use dreamvm_rust_process::spawn_rust_process;
use dreamvm_sched::Scheduler;
use erly_etf::Term as EtfTerm;
use erly_node_substrate::{SpawnMfa, SpawnOpts as ErpcSpawnOpts, SpawnRequest};
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";
const CARRYING_PEER: &str = "carrier@127.0.0.1";
const REQUESTER_NODE: &str = "requester@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

/// A multi-thread runtime so the erpc drive task makes progress (recv + the
/// per-request `tokio::spawn`ed handler) while the test thread polls `run_one` to
/// drain the resulting HostOps.
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

/// Build an inbound `erpc:execute_call(Ref, M, F, ArgList)` spawn request from
/// `requester`, mirroring what the dist layer surfaces for an inbound
/// `erpc:call(Node, M, F, A)`. `call_ref` is the erpc correlation ref carried in
/// the arg list (the requester monitors the work pid under it); `request_ref` is
/// the SPAWN_REQUEST correlation ref. The host replies `Accepted` and the result
/// exit carries `call_ref`.
fn erpc_spawn_request(requester: &ErlPid, request_ref: &ErlRef, call_ref: &ErlRef) -> SpawnRequest {
    // erpc:execute_call/4 arg list: [Ref, M, F, ArgList].
    let args = EtfTerm::List {
        elements: vec![
            EtfTerm::Reference(call_ref.clone()),
            EtfTerm::Atom(atom("erlang")),
            EtfTerm::Atom(atom("node")),
            EtfTerm::Nil,
        ],
        tail: Box::new(EtfTerm::Nil),
    };
    SpawnRequest {
        from: requester.clone(),
        ref_: request_ref.clone(),
        // OTP carries the group leader in a dedicated SPAWN_REQUEST control
        // field, not the opts list; the requester is its own GL for this test.
        group_leader: requester.clone(),
        mfa: SpawnMfa {
            module: atom("erpc"),
            function: atom("execute_call"),
            arity: 4,
        },
        args,
        opts: ErpcSpawnOpts {
            link: false,
            monitor: true,
            ..Default::default()
        },
        trace_token: None,
    }
}

#[test]
fn erpc_spawn_reply_retains_requester_and_independent_carrying_peer() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    // The erpc host supervisor (no registered name; erpc is a per-request
    // handler). spawn_rust_process gives us the supervisor pid + the handle the
    // drive task's lifecycle hangs off of.
    let (supervised, inbound, handle) = SupervisedErpcHost::new();
    let (supervisor_pid, _host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut())
            .expect("test process capacity");

    // The handler: return a fixed atom result. (The result is delivered as an
    // exit signal to the monitored work pid; this test asserts the SPAWN_REPLY
    // routing, the Decision 2b guard -- the monitor-down result unwrap is
    // BEAM-native dist machinery proven by daemon_spawn_reply_monitor.rs.)
    SupervisedErpcHost::start(
        supervisor_pid,
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            query_tx: None,
        },
        |_call| async move { EtfTerm::Atom(Atom::from_utf8(b"pong").expect("atom")) },
        rt.handle(),
    );

    // The requester lives on a PEER node (the inbound erpc:call came from there).
    // Its pid is what the SPAWN_REPLY must route back to.
    let requester = ErlPid::new(atom(REQUESTER_NODE), 7, 0, 1);
    let request_ref = ErlRef::new(atom(REQUESTER_NODE), 0, &[1, 0, 0]).expect("request ref");
    let call_ref = ErlRef::new(atom(REQUESTER_NODE), 0, &[2, 0, 0]).expect("call ref");
    let carrying_peer = erly_symbols::NodeName::parse(CARRYING_PEER).expect("valid carrying peer");

    // Forward the inbound erpc spawn request onto the host's typed channel (what
    // the scheduler dist drain does for an erpc:execute_call/4 MFA).
    assert!(
        handle.forward(
            carrying_peer.clone(),
            erpc_spawn_request(&requester, &request_ref, &call_ref),
        ),
        "the erpc host must accept the forwarded spawn request"
    );

    // Poll: drive the scheduler so drain_host_ops applies the host's
    // HostOp::SpawnReply onto pending_dist_spawn_req_replies, then read it.
    let reply = poll_for_spawn_reply(&mut sched, 300);

    // --- The Decision 2b guard: the reply routes to the REAL requester. ---
    assert_eq!(
        reply.to.to_erly(),
        requester,
        "SPAWN_REPLY `to` must be the real requester pid (not the node-local \
         sentinel) -- the resolve-not-hang Decision 2b kills"
    );
    assert_eq!(
        reply.peer_node, carrying_peer,
        "SPAWN_REPLY must route on the connection that carried the request"
    );
    assert_eq!(
        reply.request_id.to_erly(),
        request_ref,
        "SPAWN_REPLY must correlate to the request ref"
    );
    // Accepted: the host allocated a work pid (result is Some), on this node.
    let work_pid = reply
        .result
        .as_ref()
        .expect("erpc spawn request must be Accepted with a work pid");
    assert_eq!(
        work_pid.node_atom(),
        atom(NODE),
        "the allocated work pid is local to the accepting node"
    );
    assert!(
        reply.error_reason.is_empty(),
        "an Accepted reply carries no error reason, got {:?}",
        reply.error_reason
    );

    drop(rt);
}

/// Poll `run_one` until a `PendingDistSpawnReply` has been queued (the host's
/// HostOp::SpawnReply drained), and return it.
fn poll_for_spawn_reply(
    sched: &mut Scheduler,
    tries: usize,
) -> dreamvm_process::PendingDistSpawnReply {
    for _ in 0..tries {
        let _ = sched.run_one();
        let mut replies = sched
            .process_table_mut()
            .take_pending_dist_spawn_req_replies();
        if let Some(reply) = replies.pop() {
            assert!(
                replies.is_empty(),
                "exactly one spawn reply expected from a single request"
            );
            return reply;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("erpc host never queued a SPAWN_REPLY within {tries} slots");
}

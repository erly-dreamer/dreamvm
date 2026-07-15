//! ADR 0015 C10 proof: the `global_name_server` registry host serves the
//! `global` gen_server protocol over the `NodeSubstrate` seam, and its
//! liveness/registry logic reads the AUTHORITATIVE `ProcessTable` via the
//! SubstrateQuery hatch.
//!
//! The full seam against the REAL pieces, no mocks:
//!
//! - a real `dreamvm_sched::Scheduler` owning a real `ProcessTable` (so C2's
//!   `drain_host_ops` AND C10's `drain_substrate_queries` run end-to-end);
//! - the real erly `erly_global_host_core::GlobalHost` registry;
//! - the real `dreamvm_node_substrate::DreamSubstrateTx` built with the
//!   authoritative-read query channel (`with_query`).
//!
//! Two legs:
//!
//! 1. `{register, Name, Pid}` -> `yes`, then `{whereis_name, Name}` -> the pid:
//!    a name registered through the host's gen_call protocol resolves through
//!    the host's gen_call protocol.
//! 2. The authoritative-read leg: re-registering the SAME name to a LIVE pid is
//!    rejected (`no`) -- which exercises `register_name`'s `where/1` liveness
//!    gate calling `is_process_alive` over the SubstrateQuery hatch (reading the
//!    real table, not the Tx snapshot).

#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{SubstrateWiring, SupervisedGlobalHost};
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_rust_process::spawn_rust_process;
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, ReprView, Term as DreamTerm};
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> DreamTerm {
    DreamTerm::atom_indexed(AtomIndex::pack(atom(s), 0, 0))
}

/// A multi-thread runtime so the drive task makes progress (and can BLOCK on the
/// SubstrateQuery reply) while the test thread polls `run_one` to answer it --
/// the real two-thread topology the hatch requires.
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

/// Build `{'$gen_call', {CallerPid, Mref}, Request}` and send it to the server.
fn send_gen_call(
    sched: &mut Scheduler,
    server: &ErlPid,
    caller: &ErlPid,
    mref: &ErlRef,
    request: DreamTerm,
) {
    let envelope = DreamTerm::tuple(vec![
        atom_term("$gen_call"),
        DreamTerm::tuple(vec![
            DreamTerm::pid(dreamvm_term::Pid::new(caller.clone())),
            DreamTerm::reference(dreamvm_term::Ref::new(mref.clone())),
        ]),
        request,
    ]);
    assert!(
        sched.process_table_mut().send(server, envelope),
        "gen_call must enqueue into global_name_server's mailbox"
    );
}

/// Poll `run_one` until the caller's mailbox holds a message, returning the
/// `{Mref, Reply}` reply's `Reply` element.
fn poll_for_reply(
    sched: &mut Scheduler,
    caller: &ErlPid,
    mref: &ErlRef,
    tries: usize,
) -> DreamTerm {
    for _ in 0..tries {
        let _ = sched.run_one();
        let has_msg = sched
            .process_table()
            .get(caller)
            .map(|p| !p.inbox.message_is_empty())
            .unwrap_or(false);
        if has_msg {
            let proc = sched
                .process_table_mut()
                .get_mut(caller)
                .expect("caller alive");
            if let dreamvm_mailbox::RecvResult::Consumed(msg) = proc.inbox.try_receive(|_| true) {
                let ReprView::Tuple(pair) = msg.view() else {
                    panic!("reply must be a 2-tuple {{Mref, Reply}}, got {msg:?}");
                };
                assert_eq!(pair.len(), 2, "reply tuple arity");
                match pair[0].view() {
                    ReprView::Ref(r) => {
                        assert_eq!(r.inner(), mref, "reply tag is the caller's Mref")
                    }
                    other => panic!("reply tag must be the bare Mref, got {other:?}"),
                }
                return pair[1].clone();
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("global_name_server reply never reached the caller within {tries} slots");
}

#[test]
fn global_register_whereis_roundtrip_with_authoritative_liveness() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

    // Spawn the supervisor RustProcess to get the pid global_name_server resolves to.
    let (supervised, inbound) = SupervisedGlobalHost::new();
    let (supervisor_pid, mut host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut())
            .expect("test process capacity");

    // Start the host WITH the authoritative-read query channel (the global host
    // needs it -- its register/whereis logic gates on real-table liveness).
    SupervisedGlobalHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            query_tx: Some(sched.substrate_query_sender()),
        },
        rt.handle(),
    );

    // Drain the HostOp::Register so global_name_server resolves.
    let _ = sched.run_one();
    let server_pid =
        match sched
            .process_table()
            .whereis_name(&AtomIndex::pack(atom("global_name_server"), 0, 0))
        {
            Some(RegName::Pid(p)) => p,
            other => panic!("global_name_server must resolve to a pid, got {other:?}"),
        };
    assert_eq!(
        server_pid, supervisor_pid,
        "global_name_server must bind to the supervisor pid (the driven mailbox)"
    );

    // A real, live process to register a global name onto.
    let svc_pid = sched.process_table_mut().spawn(SpawnOpts::default());

    // A caller that parks on each gen_call reply.
    let caller_pid = sched.process_table_mut().spawn(SpawnOpts::default());

    // --- Leg 1: {register, my_service, SvcPid} -> yes ---
    let mref1 = ErlRef::new(atom(NODE), 0, &[1, 0, 0]).expect("ref");
    sched
        .process_table_mut()
        .get_mut(&caller_pid)
        .unwrap()
        .status = ProcessStatus::Waiting;
    send_gen_call(
        &mut sched,
        &server_pid,
        &caller_pid,
        &mref1,
        DreamTerm::tuple(vec![
            atom_term("register"),
            atom_term("my_service"),
            DreamTerm::pid(dreamvm_term::Pid::new(svc_pid.clone())),
        ]),
    );
    let _ = host.drive(sched.process_table_mut());
    let reply1 = poll_for_reply(&mut sched, &caller_pid, &mref1, 300);
    assert!(
        matches!(reply1.view(), ReprView::Atom(a) if a.atom().as_str() == "yes"),
        "register of a fresh name to a live pid must reply `yes`, got {reply1:?}"
    );

    // --- Leg 2: {whereis_name, my_service} -> SvcPid ---
    let mref2 = ErlRef::new(atom(NODE), 0, &[2, 0, 0]).expect("ref");
    sched
        .process_table_mut()
        .get_mut(&caller_pid)
        .unwrap()
        .status = ProcessStatus::Waiting;
    send_gen_call(
        &mut sched,
        &server_pid,
        &caller_pid,
        &mref2,
        DreamTerm::tuple(vec![atom_term("whereis_name"), atom_term("my_service")]),
    );
    let _ = host.drive(sched.process_table_mut());
    let reply2 = poll_for_reply(&mut sched, &caller_pid, &mref2, 300);
    match reply2.view() {
        ReprView::Pid(p) => assert_eq!(
            p.inner(),
            &svc_pid,
            "whereis_name(my_service) must resolve to the registered pid"
        ),
        other => panic!("whereis_name must return the pid, got {other:?}"),
    }

    // --- Leg 3 (authoritative liveness): re-register the SAME name to ANOTHER
    //     live pid -> `no`. This drives register_name's where/1 gate, which
    //     calls is_process_alive(existing) over the SubstrateQuery hatch: the
    //     existing pid IS alive in the real table, so the name is taken and the
    //     re-register is refused. (A push-only snapshot, which the global host
    //     does NOT use, would mis-answer this -- proving the hatch is load
    //     bearing here.) ---
    let other_pid = sched.process_table_mut().spawn(SpawnOpts::default());
    let mref3 = ErlRef::new(atom(NODE), 0, &[3, 0, 0]).expect("ref");
    sched
        .process_table_mut()
        .get_mut(&caller_pid)
        .unwrap()
        .status = ProcessStatus::Waiting;
    send_gen_call(
        &mut sched,
        &server_pid,
        &caller_pid,
        &mref3,
        DreamTerm::tuple(vec![
            atom_term("register"),
            atom_term("my_service"),
            DreamTerm::pid(dreamvm_term::Pid::new(other_pid.clone())),
        ]),
    );
    let _ = host.drive(sched.process_table_mut());
    let reply3 = poll_for_reply(&mut sched, &caller_pid, &mref3, 300);
    assert!(
        matches!(reply3.view(), ReprView::Atom(a) if a.atom().as_str() == "no"),
        "re-register of a name held by a LIVE pid must reply `no` (the where/1 \
         liveness gate read the authoritative table over the query hatch), got {reply3:?}"
    );

    drop(rt);
}

//! ADR 0015 C10 proof: the `global_name_server` registry host serves the
//! `global` gen_server protocol over the `NodeSubstrate` seam, and its
//! liveness and registry logic uses scheduler-owned resident and name services
//! through the SubstrateQuery boundary.
//!
//! The full seam against the REAL pieces, no mocks:
//!
//! - a real `dreamvm_sched::Scheduler` owning its resident Store and process
//!   services (so host operations and substrate queries run end to end);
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
//!    rejected (`no`), which exercises `register_name`'s `where/1` liveness
//!    gate calling `is_process_alive` through the SubstrateQuery boundary
//!    (reading live scheduler state, not the Tx snapshot).

#![cfg(feature = "beam")]

mod common;

use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{SubstrateWiring, SupervisedGlobalHost};
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::{RootRustHostConfig, Scheduler};
use dreamvm_term::{AtomIndex, Pid};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> EtfTerm {
    EtfTerm::Atom(atom(s))
}

/// A multi-thread runtime so the drive task makes progress (and can BLOCK on the
/// SubstrateQuery reply) while the test thread polls `run_one` to answer it,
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
    server: &Pid,
    caller: &Pid,
    mref: &ErlRef,
    request: EtfTerm,
) {
    let envelope = EtfTerm::Tuple(vec![
        atom_term("$gen_call"),
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(caller.to_erly()),
            EtfTerm::Reference(mref.clone()),
        ]),
        request,
    ]);
    let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
        &envelope,
        sched.vm_identity_domain(),
    )
    .expect("classify gen_call source");
    assert!(
        sched
            .host_op_sender()
            .send_selected_host_source(
                server.clone(),
                dreamvm_node_substrate::SendDest::LocalPid(server.clone()),
                source,
            )
            .is_ok(),
        "gen_call must enqueue into global_name_server's mailbox"
    );
}

/// Poll `run_one` until the caller's mailbox holds a message, returning the
/// `{Mref, Reply}` reply's `Reply` element.
fn poll_for_reply(sched: &mut Scheduler, caller: &Pid, mref: &ErlRef, tries: usize) -> EtfTerm {
    for _ in 0..tries {
        let _ = sched.run_one();
        match sched.test_take_mailbox_message(caller) {
            Ok(Some(message)) => {
                let message = dreamvm_etf::owned_to_etf(message).expect("project reply ETF");
                let EtfTerm::Tuple(pair) = &message else {
                    panic!("reply must be a 2-tuple {{Mref, Reply}}, got {message:?}");
                };
                assert_eq!(pair.len(), 2, "reply tuple arity");
                match &pair[0] {
                    EtfTerm::Reference(reference) => {
                        assert_eq!(reference, mref, "reply tag is the caller's Mref")
                    }
                    other => panic!("reply tag must be the bare Mref, got {other:?}"),
                }
                return pair[1].clone();
            }
            Ok(None)
            | Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(error) => panic!("caller mailbox remains available: {error:?}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("global_name_server reply never reached the caller within {tries} slots");
}

#[test]
fn global_register_whereis_roundtrip_with_authoritative_liveness() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    // Spawn the supervisor RustProcess to get the pid global_name_server resolves to.
    let (supervised, inbound) = SupervisedGlobalHost::new();
    let supervisor_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "global-name-roundtrip"),
        )
        .expect("test process capacity");

    // Start the host WITH the authoritative-read query channel (the global host
    // needs it, since its register/whereis logic gates on real-table liveness).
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
    let server_pid = match sched.process_services().whereis_name(&AtomIndex::pack(
        atom("global_name_server"),
        0,
        0,
    )) {
        Some(RegName::Pid(p)) => p,
        other => panic!("global_name_server must resolve to a pid, got {other:?}"),
    };
    assert_eq!(
        server_pid, supervisor_pid,
        "global_name_server must bind to the supervisor pid (the driven mailbox)"
    );

    // A real, live process to register a global name onto.
    let svc_pid = sched.test_admit_resident(SpawnOpts::default());

    // A caller that parks on each gen_call reply.
    let caller_pid = sched.test_admit_resident(SpawnOpts::default());

    // --- Leg 1: {register, my_service, SvcPid} -> yes ---
    let mref1 =
        ErlRef::new(caller_pid.node_atom(), caller_pid.creation(), &[1, 0, 0]).expect("ref");
    sched
        .test_with_resident_mut_rescheduled(&caller_pid, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .expect("caller remains resident");
    send_gen_call(
        &mut sched,
        &server_pid,
        &caller_pid,
        &mref1,
        EtfTerm::Tuple(vec![
            atom_term("register"),
            atom_term("my_service"),
            EtfTerm::Pid(svc_pid.to_erly()),
        ]),
    );
    let _ = sched.run_one();
    let reply1 = poll_for_reply(&mut sched, &caller_pid, &mref1, 300);
    assert!(
        matches!(&reply1, EtfTerm::Atom(a) if a.as_str() == "yes"),
        "register of a fresh name to a live pid must reply `yes`, got {reply1:?}"
    );

    // --- Leg 2: {whereis_name, my_service} -> SvcPid ---
    let mref2 =
        ErlRef::new(caller_pid.node_atom(), caller_pid.creation(), &[2, 0, 0]).expect("ref");
    sched
        .test_with_resident_mut_rescheduled(&caller_pid, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .expect("caller remains resident");
    send_gen_call(
        &mut sched,
        &server_pid,
        &caller_pid,
        &mref2,
        EtfTerm::Tuple(vec![atom_term("whereis_name"), atom_term("my_service")]),
    );
    let _ = sched.run_one();
    let reply2 = poll_for_reply(&mut sched, &caller_pid, &mref2, 300);
    match &reply2 {
        EtfTerm::Pid(p) => assert_eq!(
            p,
            &svc_pid.to_erly(),
            "whereis_name(my_service) must resolve to the registered pid"
        ),
        other => panic!("whereis_name must return the pid, got {other:?}"),
    }

    // --- Leg 3 (authoritative liveness): re-register the SAME name to ANOTHER
    //     live pid -> `no`. This drives register_name's where/1 gate, which
    //     calls is_process_alive(existing) over the SubstrateQuery hatch: the
    //     existing pid IS alive in the real table, so the name is taken and the
    //     re-register is refused. (A push-only snapshot, which the global host
    //     does NOT use, would mis-answer this, proving the hatch is load
    //     bearing here.) ---
    let other_pid = sched.test_admit_resident(SpawnOpts::default());
    let mref3 =
        ErlRef::new(caller_pid.node_atom(), caller_pid.creation(), &[3, 0, 0]).expect("ref");
    sched
        .test_with_resident_mut_rescheduled(&caller_pid, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .expect("caller remains resident");
    send_gen_call(
        &mut sched,
        &server_pid,
        &caller_pid,
        &mref3,
        EtfTerm::Tuple(vec![
            atom_term("register"),
            atom_term("my_service"),
            EtfTerm::Pid(other_pid.to_erly()),
        ]),
    );
    let _ = sched.run_one();
    let reply3 = poll_for_reply(&mut sched, &caller_pid, &mref3, 300);
    assert!(
        matches!(&reply3, EtfTerm::Atom(a) if a.as_str() == "no"),
        "re-register of a name held by a LIVE pid must reply `no` (the where/1 \
         liveness gate read the authoritative table over the query hatch), got {reply3:?}"
    );

    drop(rt);
}

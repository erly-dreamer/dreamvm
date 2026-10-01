//! ADR 0015 C8 proof: the `group_leader` io device serves the OTP io_protocol
//! over the `NodeSubstrate` seam, end to end, against the REAL pieces -- no
//! mocks of the VM:
//!
//! - a real `dreamvm_sched::Scheduler` owning its resident Store and process
//!   services (so the reply `HostOp::Send` reaches the exact resident);
//! - the real erly `erly_io_host_core::IoHost` decoding the `{io_request, ...}`
//!   envelope and rendering chardata to the sink;
//! - the real `dreamvm_node_substrate::DreamSubstrateTx` pushing the
//!   `HostOp::Send { from: device_pid, ... }` (the Decision 2a widening).
//!
//! The round-trip: a parked caller `!`s `{io_request, From, MRef, {put_chars,
//! unicode, "Ahoy"}}` to the device pid (exactly what `io:put_chars`/`io:format`
//! sends to a process's group leader -- `stdlib/src/io.erl::io_request` /
//! `group.erl`). The device decodes it, renders "Ahoy" to the capturing sink,
//! and SENDs `{io_reply, MRef, ok}` back to the caller, which the C2 drain
//! delivers into the caller's mailbox and unparks. The test asserts BOTH the
//! sink captured the rendered text (the device did the work) AND the
//! `{io_reply, MRef, ok}` reached the caller (the Decision-2a `HostOp::Send`
//! round-trip).

#![cfg(feature = "beam")]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{IoRequest, IoSink, SubstrateWiring, SupervisedIoHost};
use dreamvm_process::{RegName, SpawnOpts};
use dreamvm_sched::{RootRustHostConfig, Scheduler};
use dreamvm_term::{AtomIndex, Pid as DreamPid};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> EtfTerm {
    EtfTerm::Atom(atom(s))
}

/// A multi-thread runtime so the drive task makes progress while the test
/// thread polls `run_one` (the real topology).
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

/// A sink that captures the rendered text of every `put_chars` it sees, so the
/// test can prove the device actually rendered the chardata (not just replied).
#[derive(Clone, Default)]
struct CaptureSink {
    captured: Arc<Mutex<String>>,
}

impl IoSink for CaptureSink {
    fn handle(&mut self, req: &IoRequest) {
        if let IoRequest::PutChars { text, .. } = req {
            self.captured.lock().expect("sink mutex").push_str(text);
        }
    }
}

/// The full C8 round-trip: a raw `{io_request, ...}` is decoded + rendered by
/// the real io device, and `{io_reply, MRef, ok}` round-trips to the caller.
#[test]
fn io_request_put_chars_renders_to_sink_and_replies_io_reply() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    // (1) Spawn the supervisor RustProcess to get the pid group_leader resolves
    //     to (the device pid).
    let (supervised, inbound) = SupervisedIoHost::new();
    let device_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "io-device-roundtrip"),
        )
        .expect("test process capacity");

    // (2) Register group_leader -> device_pid and launch the drive task with the
    //     capturing sink as the device backend.
    let captured = CaptureSink::default();
    SupervisedIoHost::start(
        device_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            // Push-only host: no authoritative-read query channel (ADR 0015 C10).
            query_tx: None,
        },
        Box::new(captured.clone()),
        rt.handle(),
    );

    // Drain the HostOp::Register so group_leader resolves to the device pid.
    let _ = sched.run_one();

    // (3) Resolve group_leader -> the device pid (proves the name binding).
    let resolved =
        match sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("group_leader"), 0, 0))
        {
            Some(RegName::Pid(p)) => p,
            other => panic!("group_leader must resolve to a pid, got {other:?}"),
        };
    assert_eq!(
        resolved, device_pid,
        "group_leader must bind to the device pid (the driven mailbox)"
    );

    // (4) A synthetic caller mailbox that receives the io_reply. This test
    // does not install a scheduler task for the caller; scheduler wakeup
    // behavior has its own tests in `dreamvm-sched`.
    let caller_pid = sched.test_admit_resident(SpawnOpts::default());

    // {io_request, CallerPid, MRef, {put_chars, unicode, "Ahoy"}} -- exactly what
    // io:put_chars sends to a process's group leader (io.erl::io_request, the
    // chars rendered as a charlist of codepoints).
    let mref = sched
        .vm_identity_domain()
        .mint_ref([7, 0, 0])
        .expect("valid test ref");
    let chars = EtfTerm::List {
        elements: "Ahoy".bytes().map(EtfTerm::SmallInteger).collect(),
        tail: Box::new(EtfTerm::Nil),
    };
    let request = EtfTerm::Tuple(vec![
        atom_term("io_request"),
        EtfTerm::Pid(caller_pid.to_erly()),
        EtfTerm::Reference(mref.to_erly()),
        EtfTerm::Tuple(vec![atom_term("put_chars"), atom_term("unicode"), chars]),
    ]);
    let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
        &request,
        sched.vm_identity_domain(),
    )
    .expect("classify io request in the caller VM");
    assert!(
        sched
            .host_op_sender()
            .send_selected_host_source(
                device_pid.clone(),
                dreamvm_node_substrate::SendDest::LocalPid(device_pid.clone()),
                source,
            )
            .is_ok(),
        "io_request must enqueue into the device's mailbox"
    );

    // (5) Drive the supervisor's mailbox -> handle_message forwards to the tokio
    //     task; the device renders to the sink and pushes HostOp::Send.
    let _ = sched.run_one();

    // (6) Poll run_one until the io_reply drains into the caller's mailbox.
    let reply_term = poll_for_reply(&mut sched, &caller_pid, 200);

    // The reply is {io_reply, MRef, ok}.
    let EtfTerm::Tuple(els) = &reply_term else {
        panic!("reply must be a 3-tuple {{io_reply, MRef, ok}}, got {reply_term:?}");
    };
    assert_eq!(els.len(), 3, "io_reply tuple arity: {els:?}");
    assert!(
        matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "io_reply"),
        "reply tag must be the io_reply atom, got {:?}",
        els[0]
    );
    match &els[1] {
        EtfTerm::Reference(r) => {
            assert_eq!(r, &mref.to_erly(), "io_reply tag must be the caller's MRef")
        }
        other => panic!("io_reply MRef must be the caller's ref, got {other:?}"),
    }
    assert!(
        matches!(&els[2], EtfTerm::Atom(a) if a.as_str() == "ok"),
        "put_chars io_reply result must be ok, got {:?}",
        els[2]
    );

    // (7) The device actually rendered the chardata to the sink (it did the
    //     work, not just replied).
    assert_eq!(
        *captured.captured.lock().expect("sink mutex"),
        "Ahoy",
        "the io device must render the put_chars chardata to the sink"
    );
}

/// Poll `run_one` until the caller's mailbox holds a message, returning it.
fn poll_for_reply(sched: &mut Scheduler, caller: &DreamPid, tries: usize) -> EtfTerm {
    for _ in 0..tries {
        let _ = sched.run_one();
        match sched.test_take_mailbox_message(caller) {
            Ok(Some(message)) => {
                return dreamvm_etf::owned_to_etf(message).expect("project io reply ETF");
            }
            Ok(None)
            | Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(error) => panic!("caller mailbox remains available: {error:?}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("io_reply never reached the caller's mailbox within {tries} slots");
}

//! ADR 0015 C8 proof: the `group_leader` io device serves the OTP io_protocol
//! over the `NodeSubstrate` seam, end to end, against the REAL pieces -- no
//! mocks of the VM:
//!
//! - a real `dreamvm_sched::Scheduler` owning a real `ProcessTable` (so C2's
//!   `drain_host_ops` applies the reply `HostOp::Send` under `&mut`);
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

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{IoRequest, IoSink, SubstrateWiring, SupervisedIoHost};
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
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

    // (1) Spawn the supervisor RustProcess to get the pid group_leader resolves
    //     to (the device pid).
    let (supervised, inbound) = SupervisedIoHost::new();
    let (device_pid, mut host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut());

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
            .process_table()
            .whereis_name(&AtomIndex::pack(atom("group_leader"), 0, 0))
        {
            Some(RegName::Pid(p)) => p,
            other => panic!("group_leader must resolve to a pid, got {other:?}"),
        };
    assert_eq!(
        resolved, device_pid,
        "group_leader must bind to the device pid (the driven mailbox)"
    );

    // (4) A caller process that parks waiting on the io_reply.
    let caller_pid = sched.process_table_mut().spawn(SpawnOpts::default());
    sched
        .process_table_mut()
        .get_mut(&caller_pid)
        .expect("caller spawned")
        .status = ProcessStatus::Waiting;

    // {io_request, CallerPid, MRef, {put_chars, unicode, "Ahoy"}} -- exactly what
    // io:put_chars sends to a process's group leader (io.erl::io_request, the
    // chars rendered as a charlist of codepoints).
    let mref = ErlRef::new(atom(NODE), 0, &[7, 0, 0]).expect("3-word ref");
    let chars = "Ahoy".chars().rev().fold(DreamTerm::nil(), |tail, c| {
        DreamTerm::cons(DreamTerm::int(c as i64), tail)
    });
    let request = DreamTerm::tuple(vec![
        atom_term("io_request"),
        DreamTerm::pid(dreamvm_term::Pid::new(caller_pid.clone())),
        DreamTerm::reference(dreamvm_term::Ref::new(mref.clone())),
        DreamTerm::tuple(vec![atom_term("put_chars"), atom_term("unicode"), chars]),
    ]);
    assert!(
        sched.process_table_mut().send(&device_pid, request),
        "io_request must enqueue into the device's mailbox"
    );

    // (5) Drive the supervisor's mailbox -> handle_message forwards to the tokio
    //     task; the device renders to the sink and pushes HostOp::Send.
    let replies = host.drive(sched.process_table_mut());
    assert!(
        replies.is_empty(),
        "the io device replies via HostOp::Send, never inline handle_message returns"
    );

    // (6) Poll run_one until the io_reply drains into the caller's mailbox.
    let reply_term = poll_for_reply(&mut sched, &caller_pid, 200);

    // The reply is {io_reply, MRef, ok}.
    let ReprView::Tuple(els) = reply_term.view() else {
        panic!("reply must be a 3-tuple {{io_reply, MRef, ok}}, got {reply_term:?}");
    };
    assert_eq!(els.len(), 3, "io_reply tuple arity: {els:?}");
    assert!(
        matches!(els[0].view(), ReprView::Atom(a) if a.atom().as_str() == "io_reply"),
        "reply tag must be the io_reply atom, got {:?}",
        els[0]
    );
    match els[1].view() {
        ReprView::Ref(r) => assert_eq!(r.inner(), &mref, "io_reply tag must be the caller's MRef"),
        other => panic!("io_reply MRef must be the caller's ref, got {other:?}"),
    }
    assert!(
        matches!(els[2].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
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

    // And the caller was unparked (Waiting -> Runnable) by the HostOp::Send.
    assert_eq!(
        sched
            .process_table()
            .get(&caller_pid)
            .map(|p| p.status.clone()),
        Some(ProcessStatus::Runnable),
        "HostOp::Send must unpark the parked io:put_chars caller"
    );
}

/// Poll `run_one` until the caller's mailbox holds a message, returning it.
fn poll_for_reply(sched: &mut Scheduler, caller: &ErlPid, tries: usize) -> DreamTerm {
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
                return msg;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("io_reply never reached the caller's mailbox within {tries} slots");
}

//! ADR 0015 C3 proof: a DREAM-local `gen_server:call(file_server_2, Req)`
//! round-trips through the supervised file-host drive task.
//!
//! This is the constructed-input integration test the C3 brief calls for (NOT
//! the real-`.beam` differential round-trip -- that is C4). It exercises the
//! full seam against the REAL pieces, no mocks:
//!
//! - a real `dreamvm_sched::Scheduler` owning a real `ProcessTable` (so C2's
//!   `drain_host_ops` runs end-to-end);
//! - the real erly `erly_file_host_core::FileHost` running `std::fs` against a
//!   real `tempfile::TempDir` sandbox;
//! - the real `dreamvm_node_substrate::DreamSubstrateTx` pushing `HostOp`s.
//!
//! The flow mirrors the design doc's park/resume trace:
//!
//! 1. `SupervisedFileHost::new` + `spawn_rust_process` -> the supervisor pid
//!    that `file_server_2` resolves to.
//! 2. `SupervisedFileHost::start` registers `file_server_2 -> supervisor_pid`
//!    (a `HostOp::Register`) and launches the tokio drive task. `run_one`
//!    drains the register so `whereis_name(file_server_2)` resolves.
//! 3. A "caller" process parks (status `Waiting`); we synthesize the
//!    `{'$gen_call', {CallerPid, Mref}, {read_file, "hello.txt"}}` envelope and
//!    `ProcessTable::send` it to the supervisor pid (what `gen_server:call`
//!    does after `whereis`).
//! 4. `RustProcessHost::drive` flushes the supervisor's mailbox ->
//!    `handle_message` forwards the envelope to the drive task.
//! 5. The drive task decodes the envelope, reads the file, and replies via the
//!    substrate -> `HostOp::Reply { from: ServerPid, to: CallerPid, ... }`.
//! 6. `run_one` drains the reply: it lands in the caller's mailbox and flips
//!    the caller `Waiting -> Runnable` (the parked `receive {Mref, Reply}`
//!    would now match).

#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{SubstrateWiring, SupervisedFileHost};
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_rust_process::spawn_rust_process;
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, ReprView, Term as DreamTerm};
use erly_file_host_core::{FileHostConfig, FileRoot};
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> DreamTerm {
    DreamTerm::atom_indexed(AtomIndex::pack(atom(s), 0, 0))
}

/// A charlist `DreamTerm` for a path string (cons of small ints, nil tail) --
/// the shape `file:read_file/1` passes for the name.
fn charlist(s: &str) -> DreamTerm {
    let mut term = DreamTerm::nil();
    for &b in s.as_bytes().iter().rev() {
        term = DreamTerm::cons(DreamTerm::int(i64::from(b)), term);
    }
    term
}

/// A multi-thread runtime so the drive task makes progress while the test
/// thread polls `run_one` (the host task and the scheduler-side polling run
/// concurrently, the real topology).
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

#[test]
fn local_gen_call_to_file_server_2_round_trips() {
    let rt = runtime();
    let dir = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("hello.txt"), b"BEAM lives").expect("seed file");

    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

    // (1) Spawn the supervisor RustProcess into the table to get its pid --
    //     the identity file_server_2 will resolve to.
    let (supervised, inbound) = SupervisedFileHost::new();
    let (supervisor_pid, mut host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut());

    // (2) Register file_server_2 -> supervisor_pid and launch the drive task.
    //     The Tx mints host self-pids from the SAME generator the table spawns
    //     from (`sched.arc_pid_gen()`, ADR 0015 C6), so a host self-pid can
    //     never collide with a table-spawned pid; file_server_2 stays bound to
    //     supervisor_pid (the host's own duplicate registration loses the race
    //     -- see the module doc).
    // `start` returns the FileDeviceDriver for the `{open, ...}` streaming path;
    // this test exercises only the whole-file `{read_file, ...}` round-trip
    // (no device pid), so the driver is unused here. The streaming-device path
    // is proven end-to-end in `file_open_device_read_line.rs`.
    let _device_driver = SupervisedFileHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            // Push-only host: no authoritative-read query channel (ADR 0015 C10).
            query_tx: None,
        },
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
        rt.handle(),
    );

    // Drain the HostOp::Register so file_server_2 resolves.
    let _ = sched.run_one();

    // (3) Resolve file_server_2 -> the supervisor pid (proves the name binding).
    let server_pid =
        match sched
            .process_table()
            .whereis_name(&AtomIndex::pack(atom("file_server_2"), 0, 0))
        {
            Some(RegName::Pid(p)) => p,
            other => panic!("file_server_2 must resolve to a pid, got {other:?}"),
        };
    assert_eq!(
        server_pid, supervisor_pid,
        "file_server_2 must bind to the supervisor pid (the driven mailbox)"
    );

    // (4) A caller process that parks on the reply.
    let caller_pid = sched.process_table_mut().spawn(SpawnOpts::default());
    sched
        .process_table_mut()
        .get_mut(&caller_pid)
        .expect("caller spawned")
        .status = ProcessStatus::Waiting;

    // The gen_server:call tag: a bare monitor Ref (local path).
    let mref = ErlRef::new(atom(NODE), 0, &[7, 0, 0]).expect("3-word ref");

    // {'$gen_call', {CallerPid, Mref}, {read_file, "hello.txt"}}
    let envelope = DreamTerm::tuple(vec![
        atom_term("$gen_call"),
        DreamTerm::tuple(vec![
            DreamTerm::pid(dreamvm_term::Pid::new(caller_pid.clone())),
            DreamTerm::reference(dreamvm_term::Ref::new(mref.clone())),
        ]),
        DreamTerm::tuple(vec![atom_term("read_file"), charlist("hello.txt")]),
    ]);

    // Deliver the envelope into the server's mailbox (what gen_server:call does
    // after whereis).
    assert!(
        sched.process_table_mut().send(&server_pid, envelope),
        "envelope must enqueue into file_server_2's mailbox"
    );

    // (5) Drive the supervisor's mailbox -> handle_message forwards to the
    //     tokio task; the task reads the file and pushes HostOp::Reply.
    let replies = host.drive(sched.process_table_mut());
    assert!(
        replies.is_empty(),
        "the file host replies via HostOp::Reply, never inline handle_message returns"
    );

    // (6) Poll run_one until the reply drains into the caller's mailbox.
    let reply_term = poll_for_reply(&mut sched, &caller_pid, 200);

    // The reply is {Mref, {ok, <<"BEAM lives">>}} -- the bare-Mref tag form.
    let ReprView::Tuple(pair) = reply_term.view() else {
        panic!("reply must be a 2-tuple {{Tag, Reply}}, got {reply_term:?}");
    };
    assert_eq!(pair.len(), 2, "reply tuple arity: {pair:?}");
    match pair[0].view() {
        ReprView::Ref(r) => assert_eq!(
            r.inner(),
            &mref,
            "reply tag must be the caller's Mref (bare-ref local path)"
        ),
        other => panic!("reply tag must be the bare Mref, got {other:?}"),
    }
    // {ok, Binary("BEAM lives")}
    match pair[1].view() {
        ReprView::Tuple(ok_pair) if ok_pair.len() == 2 => {
            assert!(
                matches!(ok_pair[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                "expected ok tag, got {:?}",
                ok_pair[0]
            );
            match ok_pair[1].view() {
                ReprView::Binary(bytes) => {
                    assert_eq!(bytes, b"BEAM lives", "round-tripped file bytes mismatch")
                }
                other => panic!("expected the file bytes as a binary, got {other:?}"),
            }
        }
        other => panic!("expected {{ok, Binary}}, got {other:?}"),
    }

    // And the caller was unparked (Waiting -> Runnable) by the HostOp::Reply
    // wakeup -- the parked `receive {Mref, Reply}` would now re-run.
    assert_eq!(
        sched
            .process_table()
            .get(&caller_pid)
            .map(|p| p.status.clone()),
        Some(ProcessStatus::Runnable),
        "HostOp::Reply must unpark the parked gen_server:call caller"
    );
}

/// Poll `run_one` until the caller's mailbox holds a message, returning it.
///
/// Each iteration runs one scheduler slot (draining any queued `HostOp`s) and
/// then checks the mailbox; a short sleep lets the concurrent tokio drive task
/// make progress between slots. Panics if no reply arrives within `tries`.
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
    panic!("file_server_2 reply never reached the caller's mailbox within {tries} slots");
}

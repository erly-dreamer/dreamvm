//! Chain-A proof: `install_file_server_2` boots the file host into a live
//! [`Scheduler`] so a `gen_server:call`-shaped request is served under the
//! scheduler's *own* `run_one` loop -- not a hand-driven `host.drive`.
//!
//! ## What this adds over `file_server_2_roundtrip`
//!
//! The C3 round-trip test (`file_server_2_roundtrip.rs`) proves the host adapter
//! works when the test manually calls `host.drive(&mut table)`. That left the
//! integration gap the Chain-A audit named: *nothing installed the host into a
//! scheduler's per-slot drive*, so a real boot never reached `file_server_2`
//! (it raised `noproc`). This test closes that gap end-to-end:
//!
//! 1. [`install_file_server_2`] does the full new -> `spawn_rust_process` ->
//!    `start` -> `install_rust_host` sequence against a real [`Scheduler`].
//! 2. A real BEAM caller process is parked (status `Waiting`) on the reply.
//! 3. The `'$gen_call'` envelope is delivered to the resolved `file_server_2`
//!    name via `ProcessTable::send` (what `gen_server:call` does after
//!    `whereis`).
//! 4. The scheduler's normal `run_one` -- via the new `drive_rust_hosts` pass --
//!    forwards the envelope to the host, which serves the file from a real
//!    on-disk sandbox and replies via `HostOp::Reply`.
//! 5. `run_one` (the adjacent `drain_host_ops`) delivers `{Tag, {ok, Bin}}` into
//!    the caller's mailbox and unparks it.
//!
//! No mocks, no manual `host.drive`: the scheduler drives the host, which is the
//! exact wiring a booted node relies on.

#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::install_file_server_2;
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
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

/// A charlist term for a path string (cons of small ints) -- the shape
/// `file:read_file/1` passes for the name.
fn charlist(s: &str) -> DreamTerm {
    let mut term = DreamTerm::nil();
    for &b in s.as_bytes().iter().rev() {
        term = DreamTerm::cons(DreamTerm::int(i64::from(b)), term);
    }
    term
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

#[test]
fn install_file_server_2_serves_read_file_under_run_one() {
    let rt = runtime();
    let dir = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("hello.txt"), b"BEAM lives").expect("seed file");

    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

    // The Chain-A unlock under test: boot file_server_2 into the scheduler.
    let supervisor_pid = install_file_server_2(
        &mut sched,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
        rt.handle(),
    );

    // Drain the HostOp::Register so the name resolves.
    let _ = sched.run_one();
    let resolved =
        sched
            .process_table()
            .whereis_name(&AtomIndex::pack(atom("file_server_2"), 0, 0));
    assert_eq!(
        resolved,
        Some(RegName::Pid(supervisor_pid.clone())),
        "install_file_server_2 must register file_server_2 to the supervisor pid"
    );

    // A caller process parked on the reply (what gen_server:call does after
    // sending the envelope).
    let caller_pid = sched.process_table_mut().spawn(SpawnOpts::default());
    sched
        .process_table_mut()
        .get_mut(&caller_pid)
        .expect("caller spawned")
        .status = ProcessStatus::Waiting;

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

    // Deliver into file_server_2's mailbox (post-whereis send) and let the
    // scheduler's OWN run_one drive the host -- no manual host.drive here.
    assert!(
        sched.process_table_mut().send(&supervisor_pid, envelope),
        "envelope must enqueue into file_server_2's mailbox"
    );

    let reply = poll_for_reply(&mut sched, &caller_pid, 200);

    // {Mref, {ok, <<"BEAM lives">>}}
    let ReprView::Tuple(pair) = reply.view() else {
        panic!("reply must be a 2-tuple {{Tag, Reply}}, got {reply:?}");
    };
    assert_eq!(pair.len(), 2, "reply tuple arity: {pair:?}");
    match pair[0].view() {
        ReprView::Ref(r) => assert_eq!(r.inner(), &mref, "reply tag must be the caller's Mref"),
        other => panic!("reply tag must be the Mref, got {other:?}"),
    }
    match pair[1].view() {
        ReprView::Tuple(ok_pair) if ok_pair.len() == 2 => {
            assert!(
                matches!(ok_pair[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                "expected ok tag, got {:?}",
                ok_pair[0]
            );
            match ok_pair[1].view() {
                ReprView::Binary(b) => assert_eq!(b, b"BEAM lives", "round-tripped bytes mismatch"),
                other => panic!("expected the file bytes as a binary, got {other:?}"),
            }
        }
        other => panic!("expected {{ok, Binary}}, got {other:?}"),
    }

    // The caller was unparked by the reply (Waiting -> Runnable).
    assert_eq!(
        sched
            .process_table()
            .get(&caller_pid)
            .map(|p| p.status.clone()),
        Some(ProcessStatus::Runnable),
        "the HostOp::Reply must unpark the parked caller"
    );
}

/// Drive `run_one` until the caller's mailbox holds a message, returning it.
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
    panic!("file_server_2 reply never reached the caller within {tries} slots");
}

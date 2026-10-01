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
//! 1. [`install_file_server_2`] joins typed scheduler admission with guarded
//!    task start against a real [`Scheduler`].
//! 2. A synthetic caller mailbox provides the reply destination.
//! 3. The `'$gen_call'` envelope enters through the installed file host's
//!    VM-scoped ingress and targets the resolved `file_server_2` process.
//! 4. The scheduler's normal `run_one` through its host drive pass
//!    forwards the envelope to the host, which serves the file from a real
//!    on-disk sandbox and replies via `HostOp::Reply`.
//! 5. `run_one` delivers `{Tag, {ok, Bin}}` into
//!    the caller's mailbox.
//!
//! No mocks, no manual `host.drive`: the scheduler drives the host, which is the
//! exact wiring a booted node relies on.

#![cfg(feature = "beam")]

mod common;

use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::install_file_server_2;
use dreamvm_process::{RegName, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, Pid};
use erly_etf::Term as EtfTerm;
use erly_file_host_core::{FileHostConfig, FileRoot};
use erly_symbols::{Atom, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> EtfTerm {
    EtfTerm::Atom(atom(s))
}

/// A charlist term for a path string (cons of small ints) -- the shape
/// `file:read_file/1` passes for the name.
fn charlist(s: &str) -> EtfTerm {
    EtfTerm::List {
        elements: s.bytes().map(EtfTerm::SmallInteger).collect(),
        tail: Box::new(EtfTerm::Nil),
    }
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

    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    // The Chain-A unlock under test: boot file_server_2 into the scheduler.
    let supervisor_pid = install_file_server_2(
        &mut sched,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
        rt.handle(),
    )
    .expect("test process capacity");

    // Drain the HostOp::Register so the name resolves.
    let _ = sched.run_one();
    let resolved =
        sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("file_server_2"), 0, 0));
    assert_eq!(
        resolved,
        Some(RegName::Pid(supervisor_pid.clone())),
        "install_file_server_2 must register file_server_2 to the supervisor pid"
    );

    // A synthetic caller mailbox receives the reply. This test does not install
    // an interpreter task; runnable wake behavior has scheduler-level coverage.
    let caller_pid = sched.test_admit_resident(SpawnOpts::default());

    let mref = ErlRef::new(atom(NODE), caller_pid.creation(), &[7, 0, 0]).expect("3-word ref");

    // {'$gen_call', {CallerPid, Mref}, {read_file, "hello.txt"}}
    let envelope = EtfTerm::Tuple(vec![
        atom_term("$gen_call"),
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(caller_pid.to_erly()),
            EtfTerm::Reference(mref.clone()),
        ]),
        EtfTerm::Tuple(vec![atom_term("read_file"), charlist("hello.txt")]),
    ]);

    // Deliver into file_server_2's mailbox (post-whereis send) and let the
    // scheduler's OWN run_one drive the host -- no manual host.drive here.
    let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
        &envelope,
        sched.vm_identity_domain(),
    )
    .expect("classify file request in the caller VM");
    // The installed file host supplies the actual host attachment; the bare
    // observer remains the protocol From and reply destination.
    sched
        .host_op_sender()
        .send_selected_host_source(
            supervisor_pid.clone(),
            dreamvm_node_substrate::SendDest::LocalPid(supervisor_pid),
            source,
        )
        .expect("envelope must enqueue into file_server_2's mailbox");

    let reply = poll_for_reply(&mut sched, &caller_pid, 200);

    // {Mref, {ok, <<"BEAM lives">>}}
    let EtfTerm::Tuple(pair) = &reply else {
        panic!("reply must be a 2-tuple {{Tag, Reply}}, got {reply:?}");
    };
    assert_eq!(pair.len(), 2, "reply tuple arity: {pair:?}");
    match &pair[0] {
        EtfTerm::Reference(r) => assert_eq!(r, &mref, "reply tag must be the caller's Mref"),
        other => panic!("reply tag must be the Mref, got {other:?}"),
    }
    match &pair[1] {
        EtfTerm::Tuple(ok_pair) if ok_pair.len() == 2 => {
            assert!(
                matches!(&ok_pair[0], EtfTerm::Atom(a) if a.as_str() == "ok"),
                "expected ok tag, got {:?}",
                ok_pair[0]
            );
            match &ok_pair[1] {
                EtfTerm::Binary(b) => {
                    assert_eq!(b.as_slice(), b"BEAM lives", "round-tripped bytes mismatch")
                }
                other => panic!("expected the file bytes as a binary, got {other:?}"),
            }
        }
        other => panic!("expected {{ok, Binary}}, got {other:?}"),
    }
}

/// Drive `run_one` until the caller's mailbox holds a message, returning it.
fn poll_for_reply(sched: &mut Scheduler, caller: &Pid, tries: usize) -> EtfTerm {
    for _ in 0..tries {
        let _ = sched.run_one();
        match sched.test_take_mailbox_message(caller) {
            Ok(Some(message)) => {
                return dreamvm_etf::owned_to_etf(message).expect("project file reply");
            }
            Ok(None)
            | Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(error) => panic!("caller mailbox remains available: {error:?}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("file_server_2 reply never reached the caller within {tries} slots");
}

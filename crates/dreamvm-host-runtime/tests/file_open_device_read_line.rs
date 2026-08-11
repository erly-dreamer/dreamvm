//! Chain-A proof: `{open, Name, Modes}` -> a `file_io_server` device pid, then
//! the `io_request` protocol over that pid round-trips through the DREAM
//! device-drive.
//!
//! ## What this adds over `file_server_2_boot_install`
//!
//! The boot-install test proves the whole-file `{read_file, ...}` surface. This
//! one proves the *streaming-device* surface that was the Chain-A gap: an
//! `{open, ...}` gen_call spawns a `file_io_server` device pid in DREAM's
//! `ProcessTable`, and a caller's `{io_request, From, ReplyAs, Req}` to that pid
//! is served by `FileHost::handle_device_event` (via the file-device service
//! installed by `install_file_server_2`) and answered with
//! `{io_reply, ReplyAs, Reply}`.
//!
//! No mocks, no interp: the real `dreamvm_sched::Scheduler` drives the real erly
//! `FileHost` over the real `DreamSubstrateTx` against a real on-disk file. The
//! caller is a bare parked process whose mailbox stands in for what OTP's
//! `file.erl` / `io.erl` would receive -- the device-drive mechanism is
//! independent of whether the caller is BEAM bytecode or a test harness.
//!
//! The real-`.beam` leg (OTP's `file.beam` autoloaded, doing `file:open/2` +
//! `file:read_line/1` / `file:path_consult/2` through the kernel-boot
//! `file_server_2` + `file_io_server`) lives in
//! `crates/dreamvm/tests/file_io_server_probe.rs` and
//! `crates/dreamvm/tests/net_adm_host_file_probe.rs` (gated on the pinned OTP
//! toolchain). This test proves the device-drive over the *native* erly host,
//! which the bare-VM (no-kernel) path uses.

#![cfg(feature = "beam")]

mod common;

use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::install_file_server_2;
use dreamvm_mailbox::RecvResult;
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, Pid, ReprView, Term as DreamTerm};
use erly_file_host_core::{FileHostConfig, FileRoot};
use erly_symbols::{Atom, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";
const DEVICE_READ_CREATION: u32 = 11;
const DEVICE_LIMIT_CREATION: u32 = 12;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> DreamTerm {
    DreamTerm::atom_indexed(AtomIndex::pack(atom(s), 0, 0))
}

/// A charlist term for a path string (cons of small ints, nil tail).
fn charlist(s: &str) -> DreamTerm {
    let mut term = DreamTerm::nil();
    for &b in s.as_bytes().iter().rev() {
        term = DreamTerm::cons(DreamTerm::int(i64::from(b)), term);
    }
    term
}

/// A proper list term `[read]`.
fn read_mode_list() -> DreamTerm {
    DreamTerm::cons(atom_term("read"), DreamTerm::nil())
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

#[test]
fn open_returns_device_pid_then_get_line_reads_content() {
    let rt = runtime();
    let dir = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("poem.txt"), b"line one\nline two\n").expect("seed file");

    let mut sched = common::scheduler_on_node_creation(
        AtomTable::default(),
        BifTable::new(),
        Some((NODE, DEVICE_READ_CREATION)),
    );

    // Boot the native erly file host and nonresident device service into the
    // scheduler -- the Chain-A streaming path under test.
    let supervisor_pid = install_file_server_2(
        &mut sched,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
        rt.handle(),
    )
    .expect("test process capacity");

    // Drain the HostOp::Register so file_server_2 resolves.
    let _ = sched.run_one();
    assert_eq!(
        sched
            .process_table()
            .whereis_name(&AtomIndex::pack(atom("file_server_2"), 0, 0)),
        Some(RegName::Pid(supervisor_pid.clone())),
        "file_server_2 must register to the supervisor pid"
    );

    // The caller process: parks on every reply (the open reply, then each
    // io_reply). Its pid is the `From` the device sends io_replies to.
    let caller_pid = sched.process_table_mut().spawn(SpawnOpts::default());
    park(&mut sched, &caller_pid);

    // ---- Step 1: {open, "poem.txt", [read]} -> {ok, DevicePid} ------------
    let open_mref = ErlRef::new(atom(NODE), DEVICE_READ_CREATION, &[1, 0, 0]).expect("3-word ref");
    let open_envelope = DreamTerm::tuple(vec![
        atom_term("$gen_call"),
        DreamTerm::tuple(vec![
            DreamTerm::pid(caller_pid.clone()),
            DreamTerm::reference(common::local_ref(&sched, open_mref.clone())),
        ]),
        DreamTerm::tuple(vec![
            atom_term("open"),
            charlist("poem.txt"),
            read_mode_list(),
        ]),
    ]);
    assert!(
        sched
            .process_table_mut()
            .send(&supervisor_pid, open_envelope),
        "open envelope must enqueue into file_server_2's mailbox"
    );

    let open_reply = poll_for_reply(&mut sched, &caller_pid, 400);
    // {Mref, {ok, DevicePid}}
    let device_pid = extract_open_ok_pid(&open_reply, &open_mref);

    // The device pid must now have a real ProcessTable slot (the file-device
    // service created it) so the upcoming io_request lands.
    assert!(
        sched.process_table().owns(&device_pid),
        "the device pid must have a live ProcessTable mailbox slot"
    );

    // ---- Step 2: io_request {get_line, latin1, ''} -> first line ----------
    park(&mut sched, &caller_pid);
    let line1 = io_get_line(
        &mut sched,
        &caller_pid,
        &device_pid,
        DEVICE_READ_CREATION,
        &[2, 0, 0],
    );
    assert_eq!(
        line1, "line one\n",
        "first get_line must return the first line"
    );

    // ---- Step 3: a second get_line -> second line (device state persists) -
    park(&mut sched, &caller_pid);
    let line2 = io_get_line(
        &mut sched,
        &caller_pid,
        &device_pid,
        DEVICE_READ_CREATION,
        &[3, 0, 0],
    );
    assert_eq!(
        line2, "line two\n",
        "second get_line must return the second line (buffered device state)"
    );

    // ---- Step 4: file_request close -> ok, and the device is torn down ----
    park(&mut sched, &caller_pid);
    let close_reply_as =
        ErlRef::new(atom(NODE), DEVICE_READ_CREATION, &[4, 0, 0]).expect("3-word ref");
    let close_req = DreamTerm::tuple(vec![
        atom_term("file_request"),
        DreamTerm::pid(caller_pid.clone()),
        DreamTerm::reference(common::local_ref(&sched, close_reply_as.clone())),
        atom_term("close"),
    ]);
    assert!(
        sched.process_table_mut().send(&device_pid, close_req),
        "close request must enqueue into the device pid's mailbox"
    );
    let close_reply = poll_for_reply(&mut sched, &caller_pid, 400);
    // {file_reply, ReplyAs, ok}
    assert_file_reply_ok(&close_reply, &close_reply_as);

    // After close, the host terminate_local'd the device; the service forgets
    // it and the scheduler reclaims the slot within a couple of slots.
    for _ in 0..50 {
        let _ = sched.run_one();
        if !sched.process_table().owns(&device_pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        !sched.process_table().owns(&device_pid),
        "the device pid's slot must be reclaimed after close"
    );
}

#[test]
fn open_returns_system_limit_without_publishing_a_device_pid() {
    let rt = runtime();
    let dir = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("poem.txt"), b"line one\n").expect("seed file");

    let mut sched = common::scheduler_on_node_creation(
        AtomTable::default(),
        BifTable::new(),
        Some((NODE, DEVICE_LIMIT_CREATION)),
    );

    install_file_server_2(
        &mut sched,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
        rt.handle(),
    )
    .expect("file_server_2 has process capacity");
    let _ = sched.run_one();

    // Leave exactly one slot beyond the runtime processes the scheduler and
    // file host installed. The caller consumes it, so device admission must
    // fail regardless of how that runtime-owned baseline evolves.
    let baseline = sched.process_table().len();
    let capped = u32::try_from(baseline + 1).expect("test process count fits u32");
    sched.process_table_mut().set_max_processes(capped);
    let caller_pid = sched
        .process_table_mut()
        .try_spawn(SpawnOpts::default())
        .expect("caller uses the final process slot");
    park(&mut sched, &caller_pid);

    let open_mref = ErlRef::new(atom(NODE), DEVICE_LIMIT_CREATION, &[9, 0, 0]).expect("3-word ref");
    let supervisor_pid =
        match sched
            .process_table()
            .whereis_name(&AtomIndex::pack(atom("file_server_2"), 0, 0))
        {
            Some(RegName::Pid(pid)) => pid,
            other => panic!("file_server_2 must be registered, got {other:?}"),
        };
    let open_envelope = DreamTerm::tuple(vec![
        atom_term("$gen_call"),
        DreamTerm::tuple(vec![
            DreamTerm::pid(caller_pid.clone()),
            DreamTerm::reference(common::local_ref(&sched, open_mref.clone())),
        ]),
        DreamTerm::tuple(vec![
            atom_term("open"),
            charlist("poem.txt"),
            read_mode_list(),
        ]),
    ]);
    assert!(
        sched
            .process_table_mut()
            .send(&supervisor_pid, open_envelope),
        "open envelope must enqueue into file_server_2's mailbox"
    );

    let reply = poll_for_reply(&mut sched, &caller_pid, 400);
    assert_open_error(&reply, &open_mref, "system_limit");
    assert_eq!(
        sched.process_table().len(),
        baseline + 1,
        "a rejected open must not publish a file-device process"
    );
}

/// Drive an `io:get_line`-shaped request through the device and return the line
/// as a String. `reply_words` seeds a unique reply-tag ref.
fn io_get_line(
    sched: &mut Scheduler,
    caller: &Pid,
    device_pid: &Pid,
    creation: u32,
    reply_words: &[u32; 3],
) -> String {
    let reply_as = ErlRef::new(atom(NODE), creation, reply_words).expect("3-word ref");
    // {io_request, From, ReplyAs, {get_line, latin1, ''}}
    let req = DreamTerm::tuple(vec![
        atom_term("io_request"),
        DreamTerm::pid(caller.clone()),
        DreamTerm::reference(common::local_ref(sched, reply_as.clone())),
        DreamTerm::tuple(vec![
            atom_term("get_line"),
            atom_term("latin1"),
            DreamTerm::nil(),
        ]),
    ]);
    assert!(
        sched.process_table_mut().send(device_pid, req),
        "io_request must enqueue into the device pid's mailbox"
    );
    let reply = poll_for_reply(sched, caller, 400);
    extract_io_reply_line(&reply, &reply_as)
}

/// Park `pid` (status `Waiting`) so it stays alive across the poll loop without
/// being treated as a fresh runnable that the scheduler would try to execute as
/// bytecode (it has none).
fn park(sched: &mut Scheduler, pid: &Pid) {
    sched
        .process_table_mut()
        .get_mut(pid)
        .expect("process alive")
        .status = ProcessStatus::Waiting;
}

/// `{Mref, {ok, DevicePid}}` -> the device pid.
fn extract_open_ok_pid(reply: &DreamTerm, expect_mref: &ErlRef) -> Pid {
    let ReprView::Tuple(pair) = reply.view() else {
        panic!("open reply must be a 2-tuple {{Mref, Reply}}, got {reply:?}");
    };
    assert_eq!(pair.len(), 2, "open reply tuple arity: {pair:?}");
    match pair[0].view() {
        ReprView::Ref(r) => {
            assert_eq!(r.to_erly(), *expect_mref, "open reply tag must be the Mref")
        }
        other => panic!("open reply tag must be the Mref, got {other:?}"),
    }
    match pair[1].view() {
        ReprView::Tuple(ok) if ok.len() == 2 => {
            assert!(
                matches!(ok[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                "open reply must be {{ok, Pid}}, got {:?}",
                ok[0]
            );
            match ok[1].view() {
                ReprView::Pid(p) => p.clone(),
                other => panic!("open reply pid slot must be a Pid, got {other:?}"),
            }
        }
        other => panic!("open reply must be {{ok, DevicePid}}, got {other:?}"),
    }
}

/// Assert the `gen_server:call` reply `{Mref, {error, Reason}}`.
fn assert_open_error(reply: &DreamTerm, expect_mref: &ErlRef, expect_reason: &str) {
    let ReprView::Tuple(pair) = reply.view() else {
        panic!("open reply must be a 2-tuple {{Mref, Reply}}, got {reply:?}");
    };
    assert_eq!(pair.len(), 2, "open reply tuple arity: {pair:?}");
    match pair[0].view() {
        ReprView::Ref(r) => {
            assert_eq!(r.to_erly(), *expect_mref, "open reply tag must be the Mref")
        }
        other => panic!("open reply tag must be the Mref, got {other:?}"),
    }
    let ReprView::Tuple(error) = pair[1].view() else {
        panic!("open reply must be {{error, Reason}}, got {:?}", pair[1]);
    };
    assert_eq!(error.len(), 2, "open error tuple arity: {error:?}");
    assert!(
        matches!(error[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
        "open reply must be {{error, Reason}}, got {:?}",
        pair[1]
    );
    assert!(
        matches!(error[1].view(), ReprView::Atom(a) if a.atom().as_str() == expect_reason),
        "open error reason must be {expect_reason}, got {:?}",
        error[1]
    );
}

/// `{io_reply, ReplyAs, Line}` -> the line as a String (latin1 charlist).
fn extract_io_reply_line(reply: &DreamTerm, expect_reply_as: &ErlRef) -> String {
    let ReprView::Tuple(t) = reply.view() else {
        panic!("io_reply must be a 3-tuple, got {reply:?}");
    };
    assert_eq!(t.len(), 3, "io_reply arity: {t:?}");
    assert!(
        matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "io_reply"),
        "io_reply tag mismatch: {:?}",
        t[0]
    );
    match t[1].view() {
        ReprView::Ref(r) => assert_eq!(
            r.to_erly(),
            *expect_reply_as,
            "io_reply ReplyAs must echo the request's tag"
        ),
        other => panic!("io_reply ReplyAs must be the ref, got {other:?}"),
    }
    charlist_to_string(&t[2])
}

/// `{file_reply, ReplyAs, ok}` assertion.
fn assert_file_reply_ok(reply: &DreamTerm, expect_reply_as: &ErlRef) {
    let ReprView::Tuple(t) = reply.view() else {
        panic!("file_reply must be a 3-tuple, got {reply:?}");
    };
    assert_eq!(t.len(), 3, "file_reply arity: {t:?}");
    assert!(
        matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "file_reply"),
        "file_reply tag mismatch: {:?}",
        t[0]
    );
    match t[1].view() {
        ReprView::Ref(r) => {
            assert_eq!(r.to_erly(), *expect_reply_as, "file_reply ReplyAs mismatch")
        }
        other => panic!("file_reply ReplyAs must be the ref, got {other:?}"),
    }
    assert!(
        matches!(t[2].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "file_reply payload must be ok, got {:?}",
        t[2]
    );
}

/// Decode a latin1 charlist (list of small ints) into a String.
fn charlist_to_string(term: &DreamTerm) -> String {
    let mut s = String::new();
    let mut cur = term.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return s,
            ReprView::Cons(h, t) => {
                match h.view() {
                    ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => {
                        s.push(char::from_u32(n as u32).expect("valid codepoint"));
                    }
                    other => panic!("charlist element must be a codepoint int, got {other:?}"),
                }
                cur = t.clone();
            }
            other => panic!("expected a charlist, got {other:?}"),
        }
    }
}

/// Drive `run_one` until the caller's mailbox holds a message, returning it.
/// Each iteration runs one slot (draining HostOps + driving the hosts) then
/// checks the mailbox; a short sleep lets the concurrent tokio drive task make
/// progress between slots.
fn poll_for_reply(sched: &mut Scheduler, caller: &Pid, tries: usize) -> DreamTerm {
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
            if let RecvResult::Consumed(msg) = proc.inbox.try_receive(|_| true) {
                return msg;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("device reply never reached the caller within {tries} slots");
}

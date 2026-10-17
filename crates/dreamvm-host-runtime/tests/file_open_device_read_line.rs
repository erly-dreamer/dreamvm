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
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, Pid};
use erly_etf::Term as EtfTerm;
use erly_file_host_core::{FileHostConfig, FileRoot};
use erly_symbols::{Atom, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";
const DEVICE_READ_CREATION: u32 = 11;
const DEVICE_LIMIT_CREATION: u32 = 12;
const DEVICE_ORPHAN_CREATION: u32 = 13;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> EtfTerm {
    EtfTerm::Atom(atom(s))
}

/// A charlist term for a path string (cons of small ints, nil tail).
fn charlist(s: &str) -> EtfTerm {
    EtfTerm::List {
        elements: s.bytes().map(EtfTerm::SmallInteger).collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

/// A proper list term `[read]`.
fn read_mode_list() -> EtfTerm {
    EtfTerm::List {
        elements: vec![atom_term("read")],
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
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("file_server_2"), 0, 0)),
        Some(RegName::Pid(supervisor_pid.clone())),
        "file_server_2 must register to the supervisor pid"
    );

    // The caller process: parks on every reply (the open reply, then each
    // io_reply). Its pid is the `From` the device sends io_replies to.
    let caller_pid = sched.test_admit_resident(SpawnOpts::default());
    park(&mut sched, &caller_pid);

    // ---- Step 1: {open, "poem.txt", [read]} -> {ok, DevicePid} ------------
    let open_mref = ErlRef::new(atom(NODE), DEVICE_READ_CREATION, &[1, 0, 0]).expect("3-word ref");
    let open_envelope = EtfTerm::Tuple(vec![
        atom_term("$gen_call"),
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(caller_pid.to_erly()),
            EtfTerm::Reference(open_mref.clone()),
        ]),
        EtfTerm::Tuple(vec![
            atom_term("open"),
            charlist("poem.txt"),
            read_mode_list(),
        ]),
    ]);
    assert!(
        send_request(&sched, &supervisor_pid, &open_envelope),
        "open envelope must enqueue into file_server_2's mailbox"
    );

    let open_reply = poll_for_reply(&mut sched, &caller_pid, 400, "file open");
    // {Mref, {ok, DevicePid}}
    let device_pid = extract_open_ok_pid(&sched, &open_reply, &open_mref);

    // The device pid must now have a real ProcessTable slot (the file-device
    // service created it) so the upcoming io_request lands.
    assert!(
        sched.test_contains_resident(&device_pid),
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
    let close_req = EtfTerm::Tuple(vec![
        atom_term("file_request"),
        EtfTerm::Pid(caller_pid.to_erly()),
        EtfTerm::Reference(close_reply_as.clone()),
        atom_term("close"),
    ]);
    assert!(
        send_request(&sched, &device_pid, &close_req),
        "close request must enqueue into the device pid's mailbox"
    );
    let close_reply = poll_for_reply(&mut sched, &caller_pid, 400, "device close");
    // {file_reply, ReplyAs, ok}
    assert_file_reply_ok(&close_reply, &close_reply_as);

    // After close, the host terminate_local'd the device; the service forgets
    // it and the scheduler reclaims the slot within a couple of slots.
    for _ in 0..50 {
        let _ = sched.run_one();
        if !sched.test_contains_resident(&device_pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        !sched.test_contains_resident(&device_pid),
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
    let baseline = sched.test_resident_count();
    let capped = u32::try_from(baseline + 1).expect("test process count fits u32");
    sched.set_max_processes(capped);
    let caller_pid = sched
        .try_test_admit_resident(SpawnOpts::default())
        .expect("caller uses the final process slot");
    park(&mut sched, &caller_pid);

    let open_mref = ErlRef::new(atom(NODE), DEVICE_LIMIT_CREATION, &[9, 0, 0]).expect("3-word ref");
    let supervisor_pid =
        match sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("file_server_2"), 0, 0))
        {
            Some(RegName::Pid(pid)) => pid,
            other => panic!("file_server_2 must be registered, got {other:?}"),
        };
    let open_envelope = EtfTerm::Tuple(vec![
        atom_term("$gen_call"),
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(caller_pid.to_erly()),
            EtfTerm::Reference(open_mref.clone()),
        ]),
        EtfTerm::Tuple(vec![
            atom_term("open"),
            charlist("poem.txt"),
            read_mode_list(),
        ]),
    ]);
    assert!(
        send_request(&sched, &supervisor_pid, &open_envelope),
        "open envelope must enqueue into file_server_2's mailbox"
    );

    let reply = poll_for_reply(&mut sched, &caller_pid, 400, "capacity-limited file open");
    assert_open_error(&reply, &open_mref, "system_limit");
    assert_eq!(
        sched.test_resident_count(),
        baseline + 1,
        "a rejected open must not publish a file-device process"
    );
}

/// OTP links each `file_io_server` to the `file_server` that opened it, so
/// killing the server takes its open devices with it. A device left behind as a
/// bare mailbox would hang every later `file:read/2` on it forever.
#[test]
fn killing_the_file_server_takes_its_open_devices_with_it() {
    let rt = runtime();
    let dir = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("poem.txt"), b"line one\n").expect("seed file");

    let mut sched = common::scheduler_on_node_creation(
        AtomTable::default(),
        BifTable::new(),
        Some((NODE, DEVICE_ORPHAN_CREATION)),
    );
    let supervisor_pid = install_file_server_2(
        &mut sched,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
        rt.handle(),
    )
    .expect("test process capacity");
    let _ = sched.run_one();

    let caller_pid = sched.test_admit_resident(SpawnOpts::default());
    park(&mut sched, &caller_pid);
    let open_mref =
        ErlRef::new(atom(NODE), DEVICE_ORPHAN_CREATION, &[1, 0, 0]).expect("3-word ref");
    let open_envelope = EtfTerm::Tuple(vec![
        atom_term("$gen_call"),
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(caller_pid.to_erly()),
            EtfTerm::Reference(open_mref.clone()),
        ]),
        EtfTerm::Tuple(vec![
            atom_term("open"),
            charlist("poem.txt"),
            read_mode_list(),
        ]),
    ]);
    assert!(send_request(&sched, &supervisor_pid, &open_envelope));
    let open_reply = poll_for_reply(&mut sched, &caller_pid, 400, "file open");
    let device_pid = extract_open_ok_pid(&sched, &open_reply, &open_mref);
    assert!(sched.test_contains_resident(&device_pid));

    let kill = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
        &atom_term("kill"),
        sched.vm_identity_domain(),
    )
    .expect("classify exit reason in this VM");
    sched
        .host_op_sender()
        .send_selected_exit_source(caller_pid.clone(), supervisor_pid.clone(), kill, None)
        .expect("kill enters the signal lane");

    for _ in 0..400 {
        let _ = sched.run_one();
        if !sched.test_contains_resident(&device_pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !sched.test_contains_resident(&supervisor_pid),
        "the killed file server is gone"
    );
    assert!(
        !sched.test_contains_resident(&device_pid),
        "an open device must not outlive the file server that opened it"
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
    let req = EtfTerm::Tuple(vec![
        atom_term("io_request"),
        EtfTerm::Pid(caller.to_erly()),
        EtfTerm::Reference(reply_as.clone()),
        EtfTerm::Tuple(vec![
            atom_term("get_line"),
            atom_term("latin1"),
            EtfTerm::Nil,
        ]),
    ]);
    assert!(
        send_request(sched, device_pid, &req),
        "io_request must enqueue into the device pid's mailbox"
    );
    let reply = poll_for_reply(sched, caller, 400, "device get_line");
    extract_io_reply_line(&reply, &reply_as)
}

/// Park `pid` (status `Waiting`) so it stays alive across the poll loop without
/// being treated as a fresh runnable that the scheduler would try to execute as
/// bytecode (it has none).
fn park(sched: &mut Scheduler, pid: &Pid) {
    sched
        .test_with_resident_mut_rescheduled(pid, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .expect("process alive");
}

fn send_request(sched: &Scheduler, target: &Pid, request: &EtfTerm) -> bool {
    let subject =
        match sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("file_server_2"), 0, 0))
        {
            Some(RegName::Pid(pid)) => pid,
            other => panic!("file host must remain registered: {other:?}"),
        };
    let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
        request,
        sched.vm_identity_domain(),
    )
    .expect("classify file request in the caller VM");
    sched
        .host_op_sender()
        .send_selected_host_source(
            // Only the supervisor has a host attachment; devices own bare
            // mailboxes. The observer remains the protocol From in the envelope.
            subject,
            dreamvm_node_substrate::SendDest::LocalPid(target.clone()),
            source,
        )
        .is_ok()
}

fn tuple(term: &EtfTerm, arity: usize) -> &[EtfTerm] {
    let EtfTerm::Tuple(fields) = term else {
        panic!("expected tuple, got {term:?}")
    };
    assert_eq!(fields.len(), arity, "reply tuple arity");
    fields
}

/// `{Mref, {ok, DevicePid}}` -> the device pid.
fn extract_open_ok_pid(sched: &Scheduler, reply: &EtfTerm, expect_mref: &ErlRef) -> Pid {
    let pair = tuple(reply, 2);
    assert_eq!(
        pair[0],
        EtfTerm::Reference(expect_mref.clone()),
        "open reply tag"
    );
    let ok = tuple(&pair[1], 2);
    assert_eq!(ok[0], atom_term("ok"), "open reply status");
    let EtfTerm::Pid(pid) = &ok[1] else {
        panic!("open reply must contain a PID: {reply:?}")
    };
    common::local_pid(sched, pid.clone())
}

/// Assert the `gen_server:call` reply `{Mref, {error, Reason}}`.
fn assert_open_error(reply: &EtfTerm, expect_mref: &ErlRef, expect_reason: &str) {
    assert_eq!(
        reply,
        &EtfTerm::Tuple(vec![
            EtfTerm::Reference(expect_mref.clone()),
            EtfTerm::Tuple(vec![atom_term("error"), atom_term(expect_reason)]),
        ])
    );
}

/// `{io_reply, ReplyAs, Line}` -> the line as a String.
fn extract_io_reply_line(reply: &EtfTerm, expect_reply_as: &ErlRef) -> String {
    let fields = tuple(reply, 3);
    assert_eq!(fields[0], atom_term("io_reply"));
    assert_eq!(
        fields[1],
        EtfTerm::Reference(expect_reply_as.clone()),
        "io reply tag"
    );
    charlist_to_string(&fields[2])
}

/// Assert the complete `{file_reply, ReplyAs, ok}` response.
fn assert_file_reply_ok(reply: &EtfTerm, expect_reply_as: &ErlRef) {
    assert_eq!(
        reply,
        &EtfTerm::Tuple(vec![
            atom_term("file_reply"),
            EtfTerm::Reference(expect_reply_as.clone()),
            atom_term("ok"),
        ])
    );
}

fn charlist_to_string(term: &EtfTerm) -> String {
    match term {
        EtfTerm::Nil => String::new(),
        EtfTerm::List { elements, tail } => {
            assert_eq!(**tail, EtfTerm::Nil, "line must be a proper charlist");
            elements
                .iter()
                .map(|value| {
                    let value = match value {
                        EtfTerm::SmallInteger(value) => u32::from(*value),
                        EtfTerm::Integer(value) => {
                            u32::try_from(*value).expect("nonnegative codepoint")
                        }
                        other => panic!("charlist codepoint expected: {other:?}"),
                    };
                    char::from_u32(value).expect("valid codepoint")
                })
                .collect()
        }
        other => panic!("charlist expected: {other:?}"),
    }
}

/// Drive `run_one` until the caller's mailbox holds a message, returning it.
/// Each iteration runs one slot (draining HostOps + driving the hosts) then
/// checks the mailbox; a short sleep lets the concurrent tokio drive task make
/// progress between slots.
fn poll_for_reply(sched: &mut Scheduler, caller: &Pid, tries: usize, operation: &str) -> EtfTerm {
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
    panic!("{operation} reply never reached the caller within {tries} slots");
}

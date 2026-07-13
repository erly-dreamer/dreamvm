//! ADR 0015 C7 proof: the `code_server` query host serves real `.beam` bytes
//! through the `NodeSubstrate` seam, and the bytes it returns are real,
//! loadable, runnable bytecode.
//!
//! This is the C3 round-trip shape applied to C7 -- the full seam against the
//! REAL pieces, no mocks:
//!
//! - a real `dreamvm_sched::Scheduler` owning a real `ProcessTable` (so C2's
//!   `drain_host_ops` runs end-to-end);
//! - the real erly `erly_code_host_core::CodeHost` answering its read-only
//!   snapshot table;
//! - the real `dreamvm_node_substrate::DreamSubstrateTx` pushing `HostOp`s.
//!
//! The "real `.beam`" leg: the snapshot the host serves is built from a module
//! compiled by the `mise`-pinned OTP `erlc` (29.0.1). After the host returns
//! `{Module, Binary, Filename}` over the `{code_call, ...}` protocol (the exact
//! `code_server:call/1` path -- `code_server.erl:160-170`), the test
//! parses + lowers + registers that returned `Binary` and RUNS the loaded
//! module's exported function, proving the host served runnable bytecode.
//!
//! A second leg drives the `'$gen_call'` `all_loaded` request through
//! `reply_gen_call` -> `HostOp::Reply`, covering the gen_call reply path.
//!
//! Skips when the pinned `erlc` is absent (the same gate the code-loading
//! pipeline tests use).

#![cfg(feature = "beam")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{SubstrateWiring, SupervisedCodeHost};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_rust_process::spawn_rust_process;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, ReprView, Term as DreamTerm};
use erly_code_host_core::ModuleEntry;
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-c7-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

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

/// The full C7 round-trip: a real `.beam` is served by the host over the
/// `{code_call, ...}` protocol, and the returned bytes are loaded + run.
#[test]
fn code_call_get_object_code_serves_runnable_beam_bytes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: pinned erlc 29.0.1 not installed");
        return;
    };
    let rt = runtime();
    let dir = unique_tmpdir("get-object-code");

    // (0) Compile a real module the host will serve, and capture its bytes +
    //     path. `answer/0` returns 42 -- the value we run the loaded module to
    //     prove the served bytes are runnable.
    compile(
        &erlc,
        &dir,
        "c7_target",
        "-module(c7_target).\n-export([answer/0]).\nanswer() -> 42.\n",
    );
    let beam_path = dir.join("c7_target.beam");
    let beam_bytes = std::fs::read(&beam_path).expect("read c7_target.beam");

    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

    // (1) Spawn the supervisor RustProcess to get the pid code_server resolves to.
    let (supervised, inbound) = SupervisedCodeHost::new();
    let (supervisor_pid, mut host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut());

    // (2) Register code_server -> supervisor_pid and launch the drive task with
    //     the snapshot table built from the REAL compiled bytes.
    let modules = vec![ModuleEntry {
        module: atom("c7_target"),
        object_code: beam_bytes.clone(),
        source_path: beam_path.clone(),
    }];
    SupervisedCodeHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            // Push-only host: no authoritative-read query channel (ADR 0015 C10).
            query_tx: None,
        },
        modules,
        rt.handle(),
    );

    // Drain the HostOp::Register so code_server resolves.
    let _ = sched.run_one();

    // (3) Resolve code_server -> the supervisor pid (proves the name binding).
    let server_pid =
        match sched
            .process_table()
            .whereis_name(&AtomIndex::pack(atom("code_server"), 0, 0))
        {
            Some(RegName::Pid(p)) => p,
            other => panic!("code_server must resolve to a pid, got {other:?}"),
        };
    assert_eq!(
        server_pid, supervisor_pid,
        "code_server must bind to the supervisor pid (the driven mailbox)"
    );

    // (4) A caller process that parks on the reply.
    let caller_pid = sched.process_table_mut().spawn(SpawnOpts::default());
    sched
        .process_table_mut()
        .get_mut(&caller_pid)
        .expect("caller spawned")
        .status = ProcessStatus::Waiting;

    // {code_call, CallerPid, {get_object_code, c7_target}} -- exactly what
    // code_server:call/1 sends after monitoring code_server (code_server.erl:162).
    let request = DreamTerm::tuple(vec![
        atom_term("code_call"),
        DreamTerm::pid(dreamvm_term::Pid::new(caller_pid.clone())),
        DreamTerm::tuple(vec![atom_term("get_object_code"), atom_term("c7_target")]),
    ]);
    assert!(
        sched.process_table_mut().send(&server_pid, request),
        "code_call must enqueue into code_server's mailbox"
    );

    // (5) Drive the supervisor's mailbox -> handle_message forwards to the tokio
    //     task; the host looks up the snapshot and pushes HostOp::Send.
    let replies = host.drive(sched.process_table_mut());
    assert!(
        replies.is_empty(),
        "the code host replies via HostOp::Send, never inline handle_message returns"
    );

    // (6) Poll run_one until the reply drains into the caller's mailbox.
    let reply_term = poll_for_reply(&mut sched, &caller_pid, 200);

    // The reply is {code_server, {c7_target, Binary, Filename}}.
    let ReprView::Tuple(outer) = reply_term.view() else {
        panic!("reply must be a 2-tuple {{code_server, Reply}}, got {reply_term:?}");
    };
    assert_eq!(outer.len(), 2, "outer reply tuple arity: {outer:?}");
    assert!(
        matches!(outer[0].view(), ReprView::Atom(a) if a.atom().as_str() == "code_server"),
        "reply tag must be the code_server atom, got {:?}",
        outer[0]
    );
    let ReprView::Tuple(obj) = outer[1].view() else {
        panic!("expected {{Module, Binary, Filename}}, got {:?}", outer[1]);
    };
    assert_eq!(obj.len(), 3, "object_code tuple arity: {obj:?}");
    assert!(
        matches!(obj[0].view(), ReprView::Atom(a) if a.atom().as_str() == "c7_target"),
        "first field must be the module atom, got {:?}",
        obj[0]
    );
    let served_bytes = match obj[1].view() {
        ReprView::Binary(bytes) => bytes.to_vec(),
        other => panic!("expected the object code as a binary, got {other:?}"),
    };
    assert_eq!(
        served_bytes, beam_bytes,
        "the host must serve the exact compiled .beam bytes"
    );

    // And the caller was unparked (Waiting -> Runnable) by the HostOp::Send.
    assert_eq!(
        sched
            .process_table()
            .get(&caller_pid)
            .map(|p| p.status.clone()),
        Some(ProcessStatus::Runnable),
        "HostOp::Send must unpark the parked code_server:call caller"
    );

    // (7) The decisive "runs the loaded module" leg: parse + lower + register
    //     the bytes the host served, spawn c7_target:answer/0, and assert 42.
    //     This proves the host served real, loadable, runnable bytecode -- not
    //     an opaque blob.
    let repr = dreamvm_loader::parse_beam(&served_bytes).expect("parse served bytes");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower served");
    sched.register_module(Arc::new(module.clone()));
    let answer_fn = sched.atom_table().intern("answer").expect("intern answer");
    let runner = sched.spawn(
        module,
        EntryPoint {
            function: answer_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let value = run_for_exit_value(&mut sched, &runner, 200);
    assert!(
        matches!(value.view(), ReprView::Int(42)),
        "c7_target:answer/0 (loaded from the host-served bytes) must return 42, got {value:?}"
    );
}

/// The `'$gen_call'` `all_loaded` leg: drives the `reply_gen_call` ->
/// `HostOp::Reply` path the gen_server protocol uses, returning the snapshot as
/// `[{Module, Filename}]`.
#[test]
fn gen_call_all_loaded_returns_snapshot_over_reply_gen_call() {
    let rt = runtime();
    // The snapshot bytes need not be real .beam for all_loaded (it returns only
    // {Module, Filename}); a constructed entry keeps this leg erlc-independent.
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let (supervised, inbound) = SupervisedCodeHost::new();
    let (supervisor_pid, mut host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut());

    let modules = vec![ModuleEntry {
        module: atom("snap_mod"),
        object_code: b"FOR1\x00\x00\x00\x00BEAM".to_vec(),
        source_path: PathBuf::from("/usr/lib/erlang/snap_mod.beam"),
    }];
    SupervisedCodeHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            // Push-only host: no authoritative-read query channel (ADR 0015 C10).
            query_tx: None,
        },
        modules,
        rt.handle(),
    );
    let _ = sched.run_one();

    let server_pid =
        match sched
            .process_table()
            .whereis_name(&AtomIndex::pack(atom("code_server"), 0, 0))
        {
            Some(RegName::Pid(p)) => p,
            other => panic!("code_server must resolve, got {other:?}"),
        };

    let caller_pid = sched.process_table_mut().spawn(SpawnOpts::default());
    sched
        .process_table_mut()
        .get_mut(&caller_pid)
        .expect("caller spawned")
        .status = ProcessStatus::Waiting;

    // {'$gen_call', {CallerPid, Mref}, all_loaded} -- the bare-atom request.
    let mref = ErlRef::new(atom(NODE), 0, &[9, 0, 0]).expect("3-word ref");
    let envelope = DreamTerm::tuple(vec![
        atom_term("$gen_call"),
        DreamTerm::tuple(vec![
            DreamTerm::pid(dreamvm_term::Pid::new(caller_pid.clone())),
            DreamTerm::reference(dreamvm_term::Ref::new(mref.clone())),
        ]),
        atom_term("all_loaded"),
    ]);
    assert!(
        sched.process_table_mut().send(&server_pid, envelope),
        "gen_call must enqueue into code_server's mailbox"
    );

    let _ = host.drive(sched.process_table_mut());
    let reply_term = poll_for_reply(&mut sched, &caller_pid, 200);

    // The reply is {Mref, [{snap_mod, Filename}]} -- the bare-Mref tag form.
    let ReprView::Tuple(pair) = reply_term.view() else {
        panic!("reply must be a 2-tuple {{Tag, Reply}}, got {reply_term:?}");
    };
    assert_eq!(pair.len(), 2, "reply tuple arity: {pair:?}");
    match pair[0].view() {
        ReprView::Ref(r) => assert_eq!(r.inner(), &mref, "reply tag must be the caller's Mref"),
        other => panic!("reply tag must be the bare Mref, got {other:?}"),
    }
    // [{snap_mod, Filename}] -- a one-element proper list of a 2-tuple.
    let ReprView::Cons(head, tail) = pair[1].view() else {
        panic!("all_loaded reply must be a list, got {:?}", pair[1]);
    };
    let ReprView::Tuple(entry) = head.view() else {
        panic!("list element must be a {{Module, Filename}} tuple");
    };
    assert_eq!(entry.len(), 2, "{{Module, Filename}} arity");
    assert!(
        matches!(entry[0].view(), ReprView::Atom(a) if a.atom().as_str() == "snap_mod"),
        "all_loaded must list the snapshot module, got {:?}",
        entry[0]
    );
    assert!(
        matches!(tail.view(), ReprView::Nil),
        "one snapshot module -> a single-element proper list"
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
    panic!("code_server reply never reached the caller's mailbox within {tries} slots");
}

/// Run scheduler slots until the given pid exits normally, returning its
/// top-level return value.
fn run_for_exit_value(sched: &mut Scheduler, pid: &ErlPid, tries: usize) -> DreamTerm {
    for _ in 0..tries {
        match sched.run_one() {
            RunResult::Exited(exited, _, value) if &exited == pid => return value,
            RunResult::Exception(exc_pid, err) if &exc_pid == pid => {
                panic!("runner {pid:?} raised an exception: {err:?}");
            }
            _ => {}
        }
    }
    panic!("runner process never exited within {tries} slots");
}

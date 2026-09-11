//! K1: blocking-I/O BIF trap-and-resume + the no-wedge proof.
//!
//! These tests drive the *real* `gen_tcp:*` blocking BIFs through the scheduler
//! against live localhost sockets -- no mocks. They prove the keystone property
//! of the K1 chunk: a process that calls a blocking I/O BIF PARKS (it does not
//! `block_on` and wedge the single scheduler thread), and the scheduler keeps
//! running every other process while it waits. This is the property without
//! which a DREAM node wedges on the first Thousand-Island acceptor looping
//! `gen_tcp:accept` at `infinity`.
//!
//! They run in a dedicated test binary because they touch process-global
//! `dreamvm_resources::async_bif` state (the same isolation reasoning as
//! `async_io_delivery.rs`), serialised behind one lock so a second draining
//! scheduler cannot steal a trap result. Socket fixtures are registered in the
//! explicit VM-owned TCP registry before the scheduler starts driving it.
//!
//! A multi-thread tokio runtime backs every test: a trapping BIF spawns its I/O
//! driver task onto a tokio worker thread (NOT the scheduler thread), which is
//! exactly the production shape and the reason the scheduler thread stays free.

use std::io::Write;
use std::net::TcpStream as StdTcpStream;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifFn, BifTable};
use dreamvm_error::NativeOutcome;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, ModuleValue, Operand,
    PortableModuleAtomImage, Register,
};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, OffHeapTerm, ReprView, Term};

fn spawn_portable(
    scheduler: &mut Scheduler,
    module: DreamModule,
    entry: EntryPoint,
) -> dreamvm_term::Pid {
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate async BIF fixture module");
    scheduler.spawn_activated_module(module, entry, SpawnOpts::default())
}

/// Extract a `Term` from `NativeOutcome::Return`, panicking on `Trap`.
///
/// `NativeOutcome::Trap` is unreachable in chunk 1 of the trap-state-on-process
/// refactor; any BIF that produces it is chunk-3+ scope.
fn expect_term(br: NativeOutcome) -> Term {
    match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(e) => panic!("test BIF unexpectedly raised: {e:?}"),
        NativeOutcome::Trap(_) => unreachable!(
            "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
        ),
        NativeOutcome::Yielding(_) => {
            unreachable!("test helper BIF does not yield CPU continuations")
        }
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    }
}

/// Serialise the registry-touching trap tests in this binary.
fn trap_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A `gen_tcp:*` + `inet:*` BIF table (the same wiring the top `dreamvm` crate
/// does), so the scheduler can dispatch the real blocking BIFs.
fn bif_table_with_inet() -> BifTable {
    let mut table = BifTable::new();
    table.extend_entries(dreamvm_bif_inet::BIF_REGISTRY.iter().map(|e| {
        dreamvm_error::BifRegistration::manual(
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as BifFn,
            dreamvm_error::BifCostMetadata::legacy(),
            "dreamvm-bif-inet",
            "dreamvm_bif_inet::dispatch::BIF_REGISTRY",
        )
    }));
    table
}

/// Build a module with a single function `Name:Fun/Arity` whose body calls
/// `Mod:Fun2(X0..Xn-1)` via `CallExt` and returns its result.
///
/// `call_arity` is how many leading X-registers the called BIF consumes (the
/// process's entry args are already loaded into X[0..]).
fn call_bif_module(
    atom_table: &AtomTable,
    mod_name: &str,
    fun_name: &str,
    arity: u32,
    callee_mod: &str,
    callee_fun: &str,
    call_arity: u32,
) -> (DreamModule, AtomIndex) {
    let module_atom: erly_symbols::Atom = mod_name.parse().expect("module atom");
    let function_atom: erly_symbols::Atom = fun_name.parse().expect("function atom");
    let callee_module_atom: erly_symbols::Atom = callee_mod.parse().expect("callee module atom");
    let callee_function_atom: erly_symbols::Atom =
        callee_fun.parse().expect("callee function atom");
    let atom_image = PortableModuleAtomImage::deduplicated([
        module_atom.clone(),
        function_atom.clone(),
        callee_module_atom.clone(),
        callee_function_atom.clone(),
    ])
    .expect("portable atom image");
    let name_idx = atom_image.locus_of(&module_atom).expect("module locus");
    let fun_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let callee_mod_idx = atom_image
        .locus_of(&callee_module_atom)
        .expect("callee module locus");
    let callee_fun_idx = atom_image
        .locus_of(&callee_function_atom)
        .expect("callee function locus");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallExt {
            arity: call_arity,
            dest: ExtFunc {
                module: callee_mod_idx,
                function: callee_fun_idx,
                arity: call_arity,
                bif_slot: None,
            },
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        name_idx,
        vec![FunctionIr {
            name: fun_locus,
            arity,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, atom_table.intern(fun_name).expect("entry atom"))
}

/// Build a "return a constant" module: a runnable process that exits cleanly in
/// one slot. Used as the concurrent worker that must keep running while another
/// process is parked on a trapping BIF.
fn worker_module(atom_table: &AtomTable, name: &str) -> (DreamModule, AtomIndex) {
    let module_atom: erly_symbols::Atom = name.parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "run".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let name_idx = atom_image.locus_of(&module_atom).expect("module locus");
    let fun_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Small(99))),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        name_idx,
        vec![FunctionIr {
            name: fun_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, atom_table.intern("run").expect("entry atom"))
}

/// Listen on an ephemeral port via the real `gen_tcp:listen/2` BIF and return
/// `(listener_resource_term, port)`. Runs inside the caller's tokio context.
fn make_listener(bif_table: &BifTable) -> (Term, u16) {
    make_listener_with_mode(bif_table, b"binary")
}

fn make_listener_with_mode(bif_table: &BifTable, mode: &[u8]) -> (Term, u16) {
    let listen_ref = bif_table
        .lookup("gen_tcp", "listen", 2)
        .expect("gen_tcp:listen/2 registered");
    // Open in binary mode: OTP's gen_tcp default is `list`, and these trap
    // tests assert binary recv payloads. A real binary-wanting consumer asks
    // for `binary` explicitly; the accepted socket inherits the listener mode.
    let mode_opts = Term::cons(
        Term::atom(erly_symbols::Atom::from_utf8(mode).expect("atom")),
        Term::nil(),
    );
    let listen_args = vec![Term::from(0i64), mode_opts];
    let listen_res = expect_term(bif_table.dispatch(listen_ref, &listen_args));
    let listener = match listen_res.view() {
        ReprView::Tuple(t) if t.len() == 2 => t[1].clone(),
        other => panic!("listen returned non-ok tuple: {other:?}"),
    };

    let port_ref = bif_table
        .lookup("inet", "port", 1)
        .expect("inet:port/1 registered");
    let port_res = expect_term(bif_table.dispatch(port_ref, std::slice::from_ref(&listener)));
    let port = match port_res.view() {
        ReprView::Tuple(t) if t.len() == 2 => match t[1].view() {
            ReprView::Int(n) => n as u16,
            other => panic!("port not an int: {other:?}"),
        },
        other => panic!("inet:port returned non-ok tuple: {other:?}"),
    };
    (listener, port)
}

/// Drive `run_one` for up to `slots` slots; returns `Some(val)` if `pid` exited
/// with that value, else `None`. Sleeps briefly on `Drained` so an in-flight
/// trap driver task has time to complete.
fn drive_until_exit(sched: &mut Scheduler, pid: &dreamvm_term::Pid, slots: usize) -> Option<Term> {
    for _ in 0..slots {
        match sched.run_one() {
            RunResult::Exited(p, _, val) if &p == pid => return Some(val),
            RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(5)),
            _ => {}
        }
    }
    None
}

/// Assert a term is `{ok, <<bytes>>}`.
fn assert_ok_bytes(result: &Term, expect: &[u8]) {
    match result.view() {
        ReprView::Tuple(t) if t.len() == 2 => {
            assert!(
                matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                "expected {{ok, _}}, got {result:?}"
            );
            assert!(
                matches!(t[1].view(), ReprView::Binary(b) if b == expect),
                "expected ok payload {expect:?}, got {result:?}"
            );
        }
        other => panic!("expected {{ok, Data}} tuple, got {other:?}"),
    }
}

/// Set up a scheduler with a process parked on `gen_tcp:recv(S, 0)` against a
/// live connected socket. Returns the scheduler, the parked receiver pid, and
/// the client end (so the test can send data / close to drive the resume).
/// Asserts the receiver is `TrapWaiting` before returning.
fn setup_recv_parked() -> (Scheduler, dreamvm_term::Pid, StdTcpStream) {
    setup_recv_parked_with_mode(b"binary")
}

fn setup_recv_parked_with_mode(mode: &[u8]) -> (Scheduler, dreamvm_term::Pid, StdTcpStream) {
    let bif_table = bif_table_with_inet();
    let mut sched = Scheduler::new(AtomTable::default(), bif_table_with_inet());
    dreamvm_bif_inet::set_current_tcp_registry(sched.tcp_registry());
    let (listener, port) = make_listener_with_mode(&bif_table, mode);
    let client = StdTcpStream::connect(("127.0.0.1", port)).expect("client connect");
    let accept_ref = bif_table.lookup("gen_tcp", "accept", 1).unwrap();
    let server_sock = match &expect_term(
        bif_table.dispatch(accept_ref, std::slice::from_ref(&listener)),
    )
    .view()
    {
        ReprView::Tuple(t) if t.len() == 2 => t[1].clone(),
        other => panic!("accept returned non-ok: {other:?}"),
    };
    dreamvm_bif_inet::clear_current_tcp_registry();

    let r_atoms = AtomTable::default();
    let (r_mod, r_fun) = call_bif_module(&r_atoms, "recv_proc", "do_recv", 2, "gen_tcp", "recv", 2);
    let receiver = spawn_portable(
        &mut sched,
        r_mod,
        EntryPoint {
            function: r_fun,
            args: vec![server_sock, Term::from(0i64)],
        },
    );

    // One slot to reach + trap on the recv.
    for _ in 0..5 {
        if sched.test_with_resident(&receiver, |p| p.status.clone())
            == Some(ProcessStatus::TrapWaiting)
        {
            break;
        }
        sched.run_one();
    }
    assert_eq!(
        sched.test_with_resident(&receiver, |p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "receiver must be parked on the trapping recv before the test proceeds"
    );
    (sched, receiver, client)
}

/// REGRESSION (the silent-corruption blocker): an UNRELATED message arriving for
/// a recv-trap-parked process must NOT wake it. Before the `TrapWaiting` fix,
/// the message-wakeup path flipped the process Runnable; it resumed at the
/// post-call IP with `X[0]` = the placeholder `trap` atom (NOT `{ok, Data}`),
/// and the real result was silently dropped. This asserts: the process stays
/// parked through several slots, the unrelated message is buffered (not lost),
/// and when data finally arrives it resumes with the REAL `{ok, Data}`.
#[test]
fn unrelated_message_does_not_wake_trap_parked_process() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let (mut sched, receiver, mut client) = setup_recv_parked();

    // Send an UNRELATED message to the parked receiver (a Phoenix.PubSub
    // broadcast / gen_server cast shape: an ordinary atom message).
    let unrelated = Term::atom(erly_symbols::Atom::from_utf8(b"pubsub_broadcast").expect("atom"));
    assert!(
        sched.test_with_resident_ops(|residents| residents.send(&receiver, unrelated.clone())),
        "send to a live parked process must succeed"
    );

    // Drive several slots WITHOUT data: the receiver must STAY trap-parked. The
    // bug would have flipped it Runnable and resumed it with the `trap` atom.
    for _ in 0..20 {
        if let RunResult::Exited(p, _, val) = sched.run_one()
            && p == receiver
        {
            panic!("receiver woke early on an unrelated message and resumed with {val:?}");
        }
        assert_eq!(
            sched.test_with_resident(&receiver, |p| p.status.clone()),
            Some(ProcessStatus::TrapWaiting),
            "an unrelated message must NOT wake a trap-parked process"
        );
    }

    // The unrelated message must be BUFFERED in the receiver's mailbox while it
    // is parked -- suppressing the wake must not lose the message (a later
    // `receive` would see it). Checked while still parked, before the process
    // resumes + exits and leaves the table.
    let buffered_while_parked = sched
        .test_with_resident(&receiver, |p| p.inbox.peek_all().contains(&unrelated))
        .unwrap_or(false);
    assert!(
        buffered_while_parked,
        "the unrelated message must be buffered in the mailbox while parked, not lost"
    );

    // Now send real data: the recv driver completes and the receiver resumes
    // with the REAL {ok, Data}, never the placeholder `trap` atom.
    client.write_all(b"realdata").expect("client send");
    client.flush().ok();
    let result = drive_until_exit(&mut sched, &receiver, 200)
        .expect("receiver must resume once data arrives");
    assert_ok_bytes(&result, b"realdata");
}

/// A real passive `{mode, list}` receive builds its charlist during trap resume
/// and adopts that process-local result without a second home copy.
#[cfg(feature = "test-observability")]
#[test]
fn passive_list_recv_adopts_resume_built_charlist_once() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();
    dreamvm_bif_inet::reset_socket_list_construction_counts();
    let (mut sched, receiver, mut client) = setup_recv_parked_with_mode(b"list");

    client.write_all(b"resume-local").expect("client send");
    client.flush().ok();
    let result = drive_until_exit(&mut sched, &receiver, 200)
        .expect("list receiver resumes after data arrives");
    let ReprView::Tuple(fields) = result.view() else {
        panic!("recv must return {{ok, Data}}, got {result:?}");
    };
    assert_eq!(fields.len(), 2);
    assert!(matches!(fields[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "ok"));
    let mut bytes = Vec::new();
    let mut cursor = fields[1].clone();
    loop {
        match cursor.view() {
            ReprView::Cons(head, tail) => {
                let ReprView::Int(byte) = head.view() else {
                    panic!("charlist head must be a byte integer");
                };
                bytes.push(u8::try_from(byte).expect("charlist byte"));
                cursor = tail.clone();
            }
            ReprView::Nil => break,
            other => panic!("recv payload must be a proper charlist, got {other:?}"),
        }
    }
    assert_eq!(bytes, b"resume-local");

    let ownership = sched.trap_result_ownership_observation();
    assert_eq!(ownership.certified_local_adoptions(), 1);
    assert_eq!(ownership.home_copy_operations(), 0);
    assert_eq!(ownership.home_copy_words(), 0);
    let construction = dreamvm_bif_inet::take_socket_list_construction_counts();
    assert_eq!(construction.bytes_to_charlist_invocations, 1);
    assert_eq!(
        construction.bytes_to_charlist_input_bytes,
        bytes.len() as u64
    );
    assert_eq!(construction.list_cells_constructed, bytes.len() as u64);
}

/// REGRESSION (b): a monitor DOWN arriving for a trap-parked process must NOT
/// wake it either (the DOWN-delivery path also flips Waiting -> Runnable). The
/// process monitors a victim; the victim is killed mid-trap, delivering a DOWN
/// into the receiver's signal queue. The receiver must stay parked and resume
/// with the real `{ok, Data}`, with the DOWN buffered for later drain.
///
/// # Why signal queue, not mailbox
///
/// DOWN is now routed via `Signal::Down` in the per-process signal queue
/// rather than directly into the mailbox (`exit_process` change in the
/// "Signal::Down through signal queue" commit). The drain loop converts
/// `Signal::Down` to a mailbox message at the receiver's next `LoopRec`.
/// A trap-parked receiver resumes past its BIF call, so the conversion
/// happens when it reaches its next receive (or any `LoopRec`) after
/// resuming from the trap.  The invariant that matters is:
///
/// 1. DOWN does NOT wake a `TrapWaiting` process (the no-premature-wake
///    invariant -- the core regression this test guards).
/// 2. The DOWN is not lost -- it is queued in the signal queue and will
///    be delivered to the mailbox at the first `LoopRec` after resume.
#[test]
fn monitor_down_does_not_wake_trap_parked_process() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let (mut sched, receiver, mut client) = setup_recv_parked();

    // Spawn a victim and have the receiver monitor it (set up the monitor
    // directly via the table -- the receiver is already parked).
    let victim = sched.test_admit_resident(SpawnOpts::default());
    let mref = sched
        .vm_identity_domain()
        .mint_ref([42, 0, 0])
        .expect("the synthetic monitor reference fits the VM domain");
    sched
        .test_with_resident_ops(|residents| residents.monitor(&receiver, &victim, mref))
        .expect("monitor must register");

    // Kill the victim: exit_process enqueues a Signal::Down into the
    // receiver's signal queue.  The (pre-fix) direct-mailbox path would have
    // flipped the trap-parked receiver Runnable; the signal-queue path does
    // not (no wakeup is generated for TrapWaiting processes on signal arrival).
    sched.terminate_process(
        &victim,
        dreamvm_process::ExitReason::Abnormal(Term::atom(
            erly_symbols::Atom::from_utf8(b"boom").expect("atom"),
        )),
    );

    // Drive several slots without data: the receiver stays trap-parked.
    for _ in 0..20 {
        if let RunResult::Exited(p, _, val) = sched.run_one()
            && p == receiver
        {
            panic!("receiver woke early on a monitor DOWN and resumed with {val:?}");
        }
        assert_eq!(
            sched.test_with_resident(&receiver, |p| p.status.clone()),
            Some(ProcessStatus::TrapWaiting),
            "a monitor DOWN must NOT wake a trap-parked process"
        );
    }

    // The DOWN must be BUFFERED in the signal queue while parked (not lost).
    // After the trap resumes and the process hits its next LoopRec, drain_signals
    // converts it to a {'DOWN', Ref, process, Pid, Reason} mailbox message.
    let down_queued = sched
        .test_with_resident(&receiver, |p| !p.inbox.signal_is_empty())
        .unwrap_or(false);
    assert!(
        down_queued,
        "the monitor DOWN must be buffered in the signal queue while trap-parked, not lost"
    );

    // Real data: the receiver resumes with {ok, Data}, never the `trap` atom.
    client.write_all(b"afterdown").expect("client send");
    client.flush().ok();
    let result = drive_until_exit(&mut sched, &receiver, 200)
        .expect("receiver must resume once data arrives");
    assert_ok_bytes(&result, b"afterdown");
}

/// Failure-path: a `gen_tcp:send` traps and resumes with `ok` through the
/// scheduler (the send trap path the happy-path accept/recv tests did not
/// exercise).
#[test]
fn blocking_send_traps_and_resumes_ok() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let bif_table = bif_table_with_inet();
    let mut sched = Scheduler::new(AtomTable::default(), bif_table_with_inet());
    dreamvm_bif_inet::set_current_tcp_registry(sched.tcp_registry());
    let (listener, port) = make_listener(&bif_table);
    let _client = StdTcpStream::connect(("127.0.0.1", port)).expect("client connect");
    let accept_ref = bif_table.lookup("gen_tcp", "accept", 1).unwrap();
    let server_sock = match &expect_term(
        bif_table.dispatch(accept_ref, std::slice::from_ref(&listener)),
    )
    .view()
    {
        ReprView::Tuple(t) if t.len() == 2 => t[1].clone(),
        other => panic!("accept returned non-ok: {other:?}"),
    };
    dreamvm_bif_inet::clear_current_tcp_registry();

    let s_atoms = AtomTable::default();
    // do_send/2 receives (Socket, Data) and tail-calls gen_tcp:send/2.
    let (s_mod, s_fun) = call_bif_module(&s_atoms, "send_proc", "do_send", 2, "gen_tcp", "send", 2);
    let sender = spawn_portable(
        &mut sched,
        s_mod,
        EntryPoint {
            function: s_fun,
            args: vec![server_sock, Term::binary(b"hello-from-server".to_vec())],
        },
    );

    let result = drive_until_exit(&mut sched, &sender, 200).expect("send must resume + exit");
    assert!(
        matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "gen_tcp:send resumes with `ok`, got {result:?}"
    );
}

/// Failure-path: a `gen_tcp:connect` traps and resumes with `{ok, Socket}`
/// through the scheduler (the connect trap path; the outbound leg).
#[test]
fn blocking_connect_traps_and_resumes_ok() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    // A real listener accepting in the background (std thread) so the connect
    // completes.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let _ = listener.accept();
        std::thread::sleep(std::time::Duration::from_millis(50));
    });

    let mut sched = Scheduler::new(AtomTable::default(), bif_table_with_inet());
    let c_atoms = AtomTable::default();
    // do_connect/3 receives (Host, Port, Opts) and tail-calls gen_tcp:connect/3.
    let (c_mod, c_fun) = call_bif_module(
        &c_atoms,
        "conn_proc",
        "do_connect",
        3,
        "gen_tcp",
        "connect",
        3,
    );
    let connector = spawn_portable(
        &mut sched,
        c_mod,
        EntryPoint {
            function: c_fun,
            args: vec![
                Term::binary(b"127.0.0.1".to_vec()),
                Term::from(port as i64),
                Term::nil(),
            ],
        },
    );

    let result = drive_until_exit(&mut sched, &connector, 200).expect("connect must resume + exit");
    match result.view() {
        ReprView::Tuple(t) if t.len() == 2 => {
            assert!(
                matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                "connect resumes with {{ok, Socket}}, got {result:?}"
            );
            assert!(
                matches!(t[1].view(), ReprView::Resource(_)),
                "connect's ok payload is the socket resource"
            );
        }
        other => panic!("connect resumed with an unexpected term: {other:?}"),
    }
}

/// Failure-path: a trap that resolves to `{error, Reason}` (the peer closed
/// mid-recv) resumes the process with that error term through the scheduler --
/// the error leg, not just the happy `{ok, _}` path.
#[test]
fn recv_error_resumes_through_scheduler() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let (mut sched, receiver, client) = setup_recv_parked();

    // Close the client end: the parked recv(S, 0) sees EOF -> {error, closed}.
    drop(client);

    let result = drive_until_exit(&mut sched, &receiver, 200)
        .expect("receiver must resume with an error after the peer closes");
    match result.view() {
        ReprView::Tuple(t) if t.len() == 2 => {
            assert!(
                matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                "a peer-close recv resumes with {{error, _}}, got {result:?}"
            );
        }
        other => panic!("recv error resumed with an unexpected term: {other:?}"),
    }
}

/// Failure-path: a process killed WHILE trap-parked is cleaned up correctly --
/// the trap is cancelled, the process exits, and a late driver-task result is
/// dropped (not mis-delivered to a dead/reused pid). Driven through `run_one`.
#[test]
fn exit_while_trap_parked_cancels_trap() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let (mut sched, receiver, _client) = setup_recv_parked();
    assert!(
        sched.has_pending_traps(),
        "a trap must be in flight while the receiver is parked"
    );

    // Kill the trap-parked receiver. The abnormal exit sets Exiting (the kill
    // path is unconditional), which the scheduler drives to termination; the
    // exit cleanup cancels the dangling trap.
    sched.terminate_process(
        &receiver,
        dreamvm_process::ExitReason::Abnormal(Term::atom(
            erly_symbols::Atom::from_utf8(b"killed").expect("atom"),
        )),
    );

    // Drive to Drained: the receiver terminates, the trap is cancelled, and the
    // registry no longer reports a pending trap (so the daemon would not
    // active-spin on a phantom trap).
    for _ in 0..50 {
        if let RunResult::Drained = sched.run_one() {
            break;
        }
    }
    assert!(
        sched
            .test_with_resident(&receiver, |p| p.status == ProcessStatus::Exited)
            .unwrap_or(true),
        "the killed trap-parked receiver must be gone from the table"
    );
    assert!(
        !sched.has_pending_traps(),
        "the trap of an exited process must be cancelled (no phantom pending trap)"
    );
}

/// Push an abnormal (non-kill) exit signal onto `pid`'s queue. With
/// `trap_exit = true` on the target this is an OBSERVABLE, SURVIVABLE exit --
/// the shape that routes a `TrapWaiting` process through
/// `interrupt_trap_with_exit_signal` (the A2 seam under test below).
fn push_abnormal_exit(sched: &mut Scheduler, pid: &dreamvm_term::Pid) {
    let from = sched
        .vm_identity_domain()
        .mint_pid(4242, 0)
        .expect("the synthetic exit sender fits the VM domain");
    let reason = dreamvm_process::ExitReason::Abnormal(Term::atom(
        erly_symbols::Atom::from_utf8(b"shutdown").expect("atom"),
    ));
    sched
        .test_with_resident_mut_preserving_membership(pid, |process| {
            process.push_signal(dreamvm_process::signal_queue::Signal::Exit {
                from,
                reason,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("target must be resident");
}

/// A2 (exit-interrupt narrowing, ADR 0030): an exit signal that lands after
/// the trap's underlying op COMPLETED delivers the op's REAL result -- not
/// `{error, closed}`.
///
/// OTP parallel (source-verified, OTP-29.0): a completed dirty NIF's result
/// reaches a `trap_exit` survivor (`erl_nif.c` `erts_call_dirty_nif` schedules
/// the result unless the process is exiting); a yielding BIF continuation
/// likewise completes after the signal converts to a message. The poll-once at
/// interrupt time makes DREAM's completed case match.
///
/// The receiver parks on a REAL `gen_tcp:recv` trap (the genuine park path);
/// the test then swaps in an already-completed future carrying a distinctive
/// result -- the deterministic stand-in for "the I/O task finished right before
/// the exit signal landed" (racing a real socket write against signal delivery
/// is a timing lottery; the interrupt path itself -- observable-exit predicate,
/// poll, homing, X0 write, wake -- runs for real).
#[test]
fn exit_interrupt_delivers_completed_trap_result() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let (mut sched, receiver, _client) = setup_recv_parked();

    // The receiver survives the exit (trap_exit = true) -- the case where the
    // clobbered-result deviation was visible before A2.
    sched
        .test_with_resident_mut_preserving_membership(&receiver, |process| {
            process.flags.trap_exit = true;
        })
        .expect("receiver resident");

    // The op completes: replace the (genuinely pending) recv future with an
    // already-Ready one. Dropping the real future cancels its I/O task, which
    // is fine -- the process is still TrapWaiting on `pending_trap`.
    let marker = OffHeapTerm::detach(&Term::atom(
        erly_symbols::Atom::from_utf8(b"a2_completed_result").expect("atom"),
    ));
    sched
        .test_with_resident_mut_preserving_membership(&receiver, |proc| {
            assert!(
                proc.pending_trap.is_some(),
                "setup must leave a real trap installed"
            );
            proc.pending_trap = Some(Box::pin(async move { Ok(marker.into_term()) }));
        })
        .expect("receiver resident");

    push_abnormal_exit(&mut sched, &receiver);
    sched.wake_for_signal(receiver.clone());

    let result = drive_until_exit(&mut sched, &receiver, 50)
        .expect("receiver must resume with the completed result and run to completion");
    assert!(
        matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "a2_completed_result"),
        "the completed op's REAL result must reach the survivor, got {result:?}"
    );
}

/// The exit-interrupt poll carries the same process-local ownership proof as
/// ordinary trap draining. A completed `trap_io_build` result is therefore
/// adopted once even when a survivable exit signal wins the wake race.
#[cfg(feature = "test-observability")]
#[test]
fn exit_interrupt_adopts_completed_process_local_result() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();
    let (mut sched, receiver, _client) = setup_recv_parked();
    sched
        .test_with_resident_mut_preserving_membership(&receiver, |process| {
            process.flags.trap_exit = true;
        })
        .expect("receiver resident");

    dreamvm_resources::async_bif::set_current_pid(receiver.clone());
    let outcome = dreamvm_bif_inet::trap_io_build(async { [7_i64, 8, 9] }, |values| {
        values.into_iter().rev().fold(Term::nil(), |tail, value| {
            Term::cons(Term::int(value), tail)
        })
    })
    .expect("process-local test trap");
    dreamvm_resources::async_bif::clear_current_pid();
    let NativeOutcome::Trap(trap) = outcome else {
        panic!("expected process-local trap, got {outcome:?}");
    };
    sched
        .test_with_resident_mut_preserving_membership(&receiver, |process| {
            process.pending_trap = Some(trap);
        })
        .expect("receiver resident");

    push_abnormal_exit(&mut sched, &receiver);
    sched.wake_for_signal(receiver.clone());
    let result = drive_until_exit(&mut sched, &receiver, 50)
        .expect("receiver resumes with the process-local result");
    let (_, tail) = result.as_cons().expect("first list cell");
    let (_, tail) = tail.as_cons().expect("second list cell");
    let (_, tail) = tail.as_cons().expect("third list cell");
    assert!(tail.is_nil(), "completed result remains a proper list");

    let ownership = sched.trap_result_ownership_observation();
    assert_eq!(ownership.certified_local_adoptions(), 1);
    assert_eq!(ownership.home_copy_operations(), 0);
    assert_eq!(ownership.home_copy_words(), 0);
}

/// A2 counterpart: an exit signal that lands while the op is STILL PENDING
/// keeps the documented `{error, closed}` abandon (the deliberate promptness
/// deviation described under "Exit signals while trapped" in
/// `docs/design/native/native-boundary-substrate.md`). The recv
/// future here is the real one, genuinely pending (no data was written), so
/// the poll-once observes `Pending` for real.
#[test]
fn exit_interrupt_abandons_pending_trap_with_error_closed() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let (mut sched, receiver, _client) = setup_recv_parked();

    sched
        .test_with_resident_mut_preserving_membership(&receiver, |process| {
            process.flags.trap_exit = true;
        })
        .expect("receiver resident");

    push_abnormal_exit(&mut sched, &receiver);
    sched.wake_for_signal(receiver.clone());

    let result = drive_until_exit(&mut sched, &receiver, 50)
        .expect("receiver must resume with the abandon result and run to completion");
    match result.view() {
        ReprView::Tuple(t) if t.len() == 2 => {
            assert!(
                matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                "expected {{error, closed}}, got {result:?}"
            );
            assert!(
                matches!(t[1].view(), ReprView::Atom(a) if a.atom().as_str() == "closed"),
                "expected {{error, closed}}, got {result:?}"
            );
        }
        other => panic!("expected {{error, closed}} tuple, got {other:?}"),
    }
}

/// A2 exception arm: a COMPLETED op that finished with an exception delivers
/// that REAL exception at exit-interrupt time (mirroring
/// `resume_completed_traps`' `Err` arm), not `{error, closed}`. The receiver
/// dies with it -- observable as the uncaught-exception slot result
/// (`RunResult::Exception`).
#[test]
fn exit_interrupt_delivers_completed_trap_exception() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let (mut sched, receiver, _client) = setup_recv_parked();

    // trap_exit = true so the queued exit signal alone cannot explain an
    // abnormal death: only the injected exception can produce the marker.
    sched
        .test_with_resident_mut_preserving_membership(&receiver, |process| {
            process.flags.trap_exit = true;
        })
        .expect("receiver resident");

    let marker = OffHeapTerm::detach(&Term::atom(
        erly_symbols::Atom::from_utf8(b"a2_completed_exception").expect("atom"),
    ));
    sched
        .test_with_resident_mut_preserving_membership(&receiver, |proc| {
            proc.pending_trap = Some(Box::pin(async move {
                Err(dreamvm_error::Exception::exit(marker.into_term()))
            }));
        })
        .expect("receiver resident");

    push_abnormal_exit(&mut sched, &receiver);
    sched.wake_for_signal(receiver.clone());

    let mut observed = None;
    for _ in 0..50 {
        match sched.run_one() {
            RunResult::Exception(p, dreamvm_sched::InterpError::Exception(exc))
                if p == receiver =>
            {
                observed = Some(exc);
                break;
            }
            RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(5)),
            _ => {}
        }
    }
    let exc = observed.expect("receiver must die with the injected exception");
    assert!(
        matches!(exc.value.view(), ReprView::Atom(a) if a.atom().as_str() == "a2_completed_exception"),
        "the completed op's REAL exception must reach the process, got {:?}",
        exc.value
    );
}

/// Build a two-function module that exercises a TAIL-position cross-process
/// `erlang:process_info/2` reached through a real caller frame:
///
/// ```erlang
/// outer(Target) -> helper(Target).        %% Call (pushes a return frame)
/// helper(Target) -> erlang:process_info(Target, dictionary).  %% CallExtOnly (tail)
/// ```
///
/// `process_info(OtherPid, dictionary)` traps (the cross-process introspection
/// snapshot). Because the trapping call is in TAIL position of `helper`, the
/// trap took the `is_tail` arm; the buggy code hardcoded
/// `resume_ip = APPLY_FUN_RETURN_SENTINEL (usize::MAX)` as if `helper` were the
/// process's top-level tail call. But `helper` was called NON-tail from
/// `outer`, so there is a REAL caller frame to resume into. On resume the
/// scheduler set `task.interp.ip = usize::MAX` and the next slot faulted
/// `InstructionPointerOutOfRange` -- crashing the whole VM. This is the exact
/// shape `proc_lib:translate_initial_call/1` hit (its `get_dictionary` ->
/// `get_process_info` -> `proc_info` -> `process_info` chain is all tail calls).
fn tail_cross_process_info_module(
    atom_table: &AtomTable,
    target_arg: Term,
) -> (DreamModule, AtomIndex, Vec<Term>) {
    let atoms = [
        "pi_tail_proc",
        "outer",
        "helper",
        "erlang",
        "process_info",
        "dictionary",
    ]
    .map(|name| name.parse::<erly_symbols::Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(atoms.to_vec()).expect("portable atom image");
    let [
        module_atom,
        outer_atom,
        helper_atom,
        erlang_atom,
        process_info_atom,
        dictionary_atom,
    ] = &atoms;
    let name_idx = atom_image.locus_of(module_atom).expect("module locus");
    let outer_locus = atom_image.locus_of(outer_atom).expect("outer locus");
    let helper_idx = atom_image.locus_of(helper_atom).expect("helper locus");
    let erlang_idx = atom_image.locus_of(erlang_atom).expect("erlang locus");
    let pi_idx = atom_image
        .locus_of(process_info_atom)
        .expect("process_info locus");
    let dictionary = atom_image
        .locus_of(dictionary_atom)
        .expect("dictionary locus");

    // outer/1 @ L1: Call helper/1 (non-tail, pushes a return frame), then Return.
    // helper/1 @ L2: load `dictionary` into X[1], then CallExtOnly
    //                erlang:process_info/2 (TAIL).
    let instructions = vec![
        // --- outer/1 ---
        Instruction::Label { n: 1 },
        Instruction::Call {
            arity: 1,
            label: Label(2),
        },
        Instruction::Return,
        // --- helper/1 ---
        Instruction::Label { n: 2 },
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Atom(dictionary))),
            dst: Register::X(1),
        },
        Instruction::CallExtOnly {
            arity: 2,
            dest: ExtFunc {
                module: erlang_idx,
                function: pi_idx,
                arity: 2,
                bif_slot: None,
            },
        },
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 3);
    let module = DreamModule::with_defaults(
        atom_image,
        name_idx,
        vec![
            FunctionIr {
                name: outer_locus,
                arity: 1,
                entry: Label(1),
            },
            FunctionIr {
                name: helper_idx,
                arity: 1,
                entry: Label(2),
            },
        ],
        instructions,
        label_offsets,
    );
    (
        module,
        atom_table.intern("outer").expect("outer entry atom"),
        vec![target_arg],
    )
}

/// REGRESSION: a TAIL-position cross-process `erlang:process_info/2` trap reached
/// through a real caller frame must resume into that caller, NOT fault
/// `InstructionPointerOutOfRange` by mistaking the tail call for a top-level
/// one. Drives the scenario through the real scheduler + interp; the trap is the
/// genuine cross-process introspection snapshot (a live local target).
///
/// Before the fix, this PANICKED the scheduler thread with
/// `ip=18446744073709551615 (usize::MAX)` -- the `proc_lib:translate_initial_call`
/// crash on any non-self pid.
#[test]
fn tail_cross_process_info_resumes_into_caller_frame() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let atom_table = AtomTable::default();
    let mut sched = Scheduler::new(atom_table, BifTable::new());

    // A long-lived target to introspect: it blocks forever in a receive so it
    // stays a live LOCAL target while the introspector traps on it. Reuse the
    // recv-on-socket parking shape is overkill; a simpler infinite-loop worker
    // suffices -- but it must NOT exit, so use a self-call loop.
    let target_atom: erly_symbols::Atom = "pi_target".parse().expect("module atom");
    let loop_atom: erly_symbols::Atom = "spin".parse().expect("function atom");
    let target_image = PortableModuleAtomImage::new(vec![target_atom.clone(), loop_atom.clone()])
        .expect("portable atom image");
    let target_idx = target_image
        .locus_of(&target_atom)
        .expect("target module locus");
    let loop_locus = target_image
        .locus_of(&loop_atom)
        .expect("loop function locus");
    let target_mod = {
        // spin/0 @ L1: CallOnly spin/0 (infinite tail self-loop -> never exits,
        // stays a live target). Yields each iteration so the scheduler stays
        // responsive.
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::CallOnly {
                arity: 0,
                label: Label(1),
            },
        ];
        let mut lo = dreamvm_ir::LabelOffsets::new();
        lo.insert(Label(1), 0);
        DreamModule::with_defaults(
            target_image,
            target_idx,
            vec![FunctionIr {
                name: loop_locus,
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            lo,
        )
    };
    let loop_fun = sched.atom_table().intern("spin").expect("spin entry atom");
    let target = spawn_portable(
        &mut sched,
        target_mod,
        EntryPoint {
            function: loop_fun,
            args: vec![],
        },
    );

    // The introspector: outer(Target) -> helper(Target) -> process_info(Target,
    // dictionary), the helper's call being a TAIL call.
    let i_atoms = AtomTable::default();
    let target_term = Term::pid(target.clone());
    let (i_mod, i_fun, i_args) = tail_cross_process_info_module(&i_atoms, target_term);
    let introspector = spawn_portable(
        &mut sched,
        i_mod,
        EntryPoint {
            function: i_fun,
            args: i_args,
        },
    );

    // Drive until the introspector exits. With the bug, the scheduler thread
    // panics here (caught as a test failure). With the fix, the introspector
    // resumes into `outer`'s frame, returns, and exits with the dictionary
    // snapshot result `{dictionary, []}` (the target has an empty pdict).
    let result = drive_until_exit(&mut sched, &introspector, 500)
        .expect("introspector must resume into its caller frame and exit, not fault");
    match result.view() {
        ReprView::Tuple(t) if t.len() == 2 => {
            assert!(
                matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "dictionary"),
                "process_info(Pid, dictionary) resumes with {{dictionary, _}}, got {result:?}"
            );
            assert!(
                matches!(t[1].view(), ReprView::Nil),
                "the spinning target has an empty process dictionary, got {result:?}"
            );
        }
        other => {
            panic!("tail cross-process process_info resumed with an unexpected term: {other:?}")
        }
    }
}

/// THE no-wedge proof: a process parked on a trapping `gen_tcp:accept` does not
/// block the scheduler; a second process runs to completion while it waits, and
/// the parked process resumes with `{ok, Socket}` only once a client connects.
#[test]
fn blocking_accept_parks_and_concurrent_process_runs() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let bif_table = bif_table_with_inet();
    let atom_table = AtomTable::default();
    let mut sched = Scheduler::new(atom_table, bif_table_with_inet());
    dreamvm_bif_inet::set_current_tcp_registry(sched.tcp_registry());
    let (listener, port) = make_listener(&bif_table);
    dreamvm_bif_inet::clear_current_tcp_registry();

    // The acceptor: `accept_loop:do_accept(L) -> gen_tcp:accept(L).`
    let acc_atoms = AtomTable::default();
    let (acc_mod, acc_fun) = call_bif_module(
        &acc_atoms,
        "accept_loop",
        "do_accept",
        1,
        "gen_tcp",
        "accept",
        1,
    );
    let acceptor = spawn_portable(
        &mut sched,
        acc_mod,
        EntryPoint {
            function: acc_fun,
            args: vec![listener],
        },
    );

    // The concurrent worker: exits cleanly in one slot.
    let w_atoms = AtomTable::default();
    let (w_mod, w_fun) = worker_module(&w_atoms, "worker");
    let worker = spawn_portable(
        &mut sched,
        w_mod,
        EntryPoint {
            function: w_fun,
            args: vec![],
        },
    );

    // Drive a bounded number of slots WITHOUT a client connected. The acceptor
    // must trap+park; the worker must exit. If the blocking BIF had wedged the
    // scheduler thread (the v0.4 `block_on` bug), this loop would hang forever
    // inside the first accept slot and the worker would never run.
    let mut worker_exited = false;
    for _ in 0..50 {
        match sched.run_one() {
            RunResult::Exited(pid, _, val) if pid == worker => {
                worker_exited = true;
                assert_eq!(val, Term::from(99i64), "worker returns its constant");
            }
            RunResult::Drained => break,
            _ => {}
        }
        // The acceptor is parked (Waiting) the whole time -- never wedging.
        sched.test_with_resident(&acceptor, |p| {
            assert_ne!(
                p.status,
                ProcessStatus::Running,
                "acceptor must not be stuck Running (would mean a wedge)"
            );
        });
    }

    assert!(
        worker_exited,
        "the concurrent worker MUST run to completion while the acceptor is \
         parked on accept -- this is the no-wedge proof"
    );
    assert_eq!(
        sched.test_with_resident(&acceptor, |p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "acceptor must be PARKED on the trapping accept, not running or exited"
    );

    // Now connect a client. The accept's driver task completes, the scheduler
    // drains the trap, and the acceptor resumes with `{ok, Socket}`.
    let mut client = StdTcpStream::connect(("127.0.0.1", port)).expect("client connect");
    client.write_all(b"hi").ok();

    let mut acceptor_result = None;
    for _ in 0..200 {
        match sched.run_one() {
            RunResult::Exited(pid, _, val) if pid == acceptor => {
                acceptor_result = Some(val);
                break;
            }
            RunResult::Drained => {
                // Parked on the trap; give the driver task a moment, then loop.
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            _ => {}
        }
    }

    let result = acceptor_result.expect("acceptor must resume + exit after a client connects");
    match result.view() {
        ReprView::Tuple(t) if t.len() == 2 => {
            assert!(
                matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                "accept must resume with {{ok, Socket}}, got {result:?}"
            );
            assert!(
                matches!(t[1].view(), ReprView::Resource(_)),
                "the resumed accept result's second element is the socket resource"
            );
        }
        other => panic!("accept resumed with an unexpected term: {other:?}"),
    }
}

/// A blocking `gen_tcp:recv` on a connected socket parks; the connected client
/// only sends data later, and the process resumes with `{ok, Data}` -- proving
/// the recv (HTTP request leg) trap path end-to-end, with a concurrent worker.
#[test]
fn blocking_recv_parks_until_data_arrives() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let bif_table = bif_table_with_inet();
    let atom_table = AtomTable::default();
    let mut sched = Scheduler::new(atom_table, bif_table_with_inet());
    dreamvm_bif_inet::set_current_tcp_registry(sched.tcp_registry());
    let (listener, port) = make_listener(&bif_table);

    // Accept a connection synchronously here (off-slot: current_pid is None, so
    // the BIF runs synchronously) once a client connects, to get a server-side
    // socket resource for the recv test.
    let mut client = StdTcpStream::connect(("127.0.0.1", port)).expect("client connect");
    let accept_ref = bif_table.lookup("gen_tcp", "accept", 1).unwrap();
    let server_sock = {
        let res = expect_term(bif_table.dispatch(accept_ref, std::slice::from_ref(&listener)));
        match res.view() {
            ReprView::Tuple(t) if t.len() == 2 => t[1].clone(),
            other => panic!("accept returned non-ok: {other:?}"),
        }
    };
    dreamvm_bif_inet::clear_current_tcp_registry();

    // Receiver process: `recv_proc:do_recv(S) -> gen_tcp:recv(S, 0).`
    let r_atoms = AtomTable::default();
    // do_recv/2 receives (Socket, Length) as entry args and tail-uses both for
    // gen_tcp:recv/2; the function arity must match its 2 entry args.
    let (r_mod, r_fun) = call_bif_module(&r_atoms, "recv_proc", "do_recv", 2, "gen_tcp", "recv", 2);
    // recv/2 takes (Socket, Length); load both as entry args.
    let receiver = spawn_portable(
        &mut sched,
        r_mod,
        EntryPoint {
            function: r_fun,
            args: vec![server_sock, Term::from(0i64)],
        },
    );

    // The worker keeps the scheduler honest: it must run while recv is parked.
    let w_atoms = AtomTable::default();
    let (w_mod, w_fun) = worker_module(&w_atoms, "worker");
    let worker = spawn_portable(
        &mut sched,
        w_mod,
        EntryPoint {
            function: w_fun,
            args: vec![],
        },
    );

    // Drive without sending: recv parks, worker exits.
    let mut worker_exited = false;
    for _ in 0..50 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == worker => worker_exited = true,
            RunResult::Drained => break,
            _ => {}
        }
    }
    assert!(worker_exited, "worker runs while recv is parked");
    assert_eq!(
        sched.test_with_resident(&receiver, |p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "receiver must be parked on the trapping recv"
    );

    // Send data; the recv driver completes and the receiver resumes.
    client.write_all(b"payload").expect("client send");
    client.flush().ok();

    let mut recv_result = None;
    for _ in 0..200 {
        match sched.run_one() {
            RunResult::Exited(pid, _, val) if pid == receiver => {
                recv_result = Some(val);
                break;
            }
            RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(5)),
            _ => {}
        }
    }

    let result = recv_result.expect("receiver must resume after data arrives");
    match result.view() {
        ReprView::Tuple(t) if t.len() == 2 => {
            assert!(
                matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                "recv resumes with {{ok, Data}}, got {result:?}"
            );
            assert!(
                matches!(t[1].view(), ReprView::Binary(b) if b == b"payload"),
                "recv must deliver the bytes the client sent"
            );
        }
        other => panic!("recv resumed with an unexpected term: {other:?}"),
    }
}

/// Many acceptor processes (the Thousand-Island shape) all parked on
/// `gen_tcp:accept` at once do NOT wedge the VM: a concurrent worker still runs
/// to completion. This is the G1b-relevant proof in miniature -- 100 acceptors,
/// none of which can complete (no client connects), yet the scheduler stays
/// live and drains every other process.
#[test]
fn hundred_parked_acceptors_do_not_wedge_the_scheduler() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let bif_table = bif_table_with_inet();
    let atom_table = AtomTable::default();
    let mut sched = Scheduler::new(atom_table, bif_table_with_inet());
    dreamvm_bif_inet::set_current_tcp_registry(sched.tcp_registry());
    let (listener, _port) = make_listener(&bif_table);
    dreamvm_bif_inet::clear_current_tcp_registry();

    // Spawn 100 acceptor processes, each looping a single blocking accept.
    let mut acceptors = Vec::new();
    for i in 0..100 {
        let atoms = AtomTable::default();
        let (m, f) = call_bif_module(
            &atoms,
            &format!("acc_{i}"),
            "do_accept",
            1,
            "gen_tcp",
            "accept",
            1,
        );
        let pid = spawn_portable(
            &mut sched,
            m,
            EntryPoint {
                function: f,
                args: vec![listener.clone()],
            },
        );
        acceptors.push(pid);
    }

    // A worker that must still complete despite 100 parked acceptors.
    let w_atoms = AtomTable::default();
    let (w_mod, w_fun) = worker_module(&w_atoms, "worker");
    let worker = spawn_portable(
        &mut sched,
        w_mod,
        EntryPoint {
            function: w_fun,
            args: vec![],
        },
    );

    // Drive to Drained (all acceptors parked, worker exited). A wedge would hang
    // forever in the first accept slot; a bounded loop reaching Drained proves
    // the scheduler stayed live.
    let mut worker_exited = false;
    let mut reached_drained = false;
    for _ in 0..500 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == worker => worker_exited = true,
            RunResult::Drained => {
                reached_drained = true;
                break;
            }
            _ => {}
        }
    }

    assert!(
        worker_exited,
        "the worker MUST complete with 100 acceptors parked on accept"
    );
    assert!(
        reached_drained,
        "the scheduler MUST reach Drained (all acceptors parked) -- not wedge"
    );
    // Every acceptor is parked, none Running or exited.
    for pid in &acceptors {
        assert_eq!(
            sched.test_with_resident(pid, |p| p.status.clone()),
            Some(ProcessStatus::TrapWaiting),
            "each acceptor must be parked on its trapping accept"
        );
    }
}

// ---------------------------------------------------------------------------
// THE no-wedge proof for cross-process introspection of a TrapWaiting target.
//
// `process_info(Pid, current_function | current_stacktrace | status |
// message_queue_len)` and the LIST form `process_info(Pid, [Key, ...])` on a
// target parked in `TrapWaiting` (blocked in `gen_tcp:recv` at `infinity`) used
// to WEDGE the caller forever: the cross-process intercept parks the request
// onto the target and wakes it, but a `TrapWaiting` target never reaches its
// dispatch slot (K1: it resumes only when its trap resolves, which may be
// never), so it never serves the parked request. The scheduler now serves these
// snapshot keys off-slot from the saved task state, so the caller resumes.
//
// This is a HANG regression: the value oracle is the SHAPE (a `{Key, Value}`
// tuple / a proper list of them) plus the deterministic status mapping
// (TrapWaiting -> `waiting`, OTP's observable status for a process blocked in a
// BIF) and an empty mailbox (`message_queue_len = 0`). `drive_until_exit`
// returning `None` is the failing-first signal (the caller hung).
// ---------------------------------------------------------------------------

/// Build an introspector module `pi_introspect:probe/2` whose entry args are
/// `[TargetPid, Key]`: it calls `erlang:process_info(TargetPid, Key)` via
/// `CallExt` and returns the reply. Two entry args land in X[0]/X[1], exactly
/// the `process_info/2` argument shape.
fn process_info_probe_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
    call_bif_module(
        atom_table,
        "pi_introspect",
        "probe",
        2,
        "erlang",
        "process_info",
        2,
    )
}

/// Decompose a `{Key, Value}` 2-tuple, panicking on the wrong shape.
fn key_value(term: &Term, what: &str) -> (String, Term) {
    match term.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let k = match elems[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                other => panic!("{what} key must be an atom, got {other:?}"),
            };
            (k, elems[1].clone())
        }
        other => panic!("{what} must be a {{Key, Value}} 2-tuple, got {other:?}"),
    }
}

#[test]
fn process_info_on_trap_parked_target_does_not_wedge() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    // A receiver parked in `gen_tcp:recv` -> TrapWaiting. `client` is held so
    // the connection (and thus the recv block) stays alive for the whole test;
    // we never send data, so the target never resumes -- the exact wedge shape.
    let (mut sched, receiver, _client) = setup_recv_parked();
    let target_term = Term::pid(receiver.clone());

    // Each snapshot key, probed by its own short-lived introspector. Before the
    // fix EVERY one of these `drive_until_exit` calls returned `None` (hung).
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let i_atoms = AtomTable::default();
    let (i_mod, i_fun) = process_info_probe_module(&i_atoms);
    let probe_module = sched
        .activate_portable_module(std::sync::Arc::new(i_mod))
        .expect("activate the retained process-info probe owner");
    let probe_module_name = sched
        .atom_table()
        .existing("pi_introspect")
        .expect("probe activation interns its module name");
    for key in [
        "current_function",
        "current_stacktrace",
        "status",
        "message_queue_len",
    ] {
        let probe = sched.spawn_activated_module(
            std::sync::Arc::clone(&probe_module),
            EntryPoint {
                function: i_fun.clone(),
                args: vec![target_term.clone(), atom(key)],
            },
            SpawnOpts::default(),
        );
        let result = drive_until_exit(&mut sched, &probe, 500).unwrap_or_else(|| {
            panic!("process_info(TrapWaitingPid, {key}) WEDGED -- the caller never resumed")
        });
        let (k, v) = key_value(&result, key);
        assert_eq!(k, key, "reply key must echo the requested key");
        match key {
            // status: a `TrapWaiting` target is observably `waiting` (OTP maps a
            // process blocked in a BIF to `waiting`).
            "status" => assert!(
                matches!(v.view(), ReprView::Atom(a) if a.atom().as_str() == "waiting"),
                "TrapWaiting target -> {{status, waiting}}, got {result:?}"
            ),
            // message_queue_len: the receiver has drained nothing into its
            // mailbox, so it is 0.
            "message_queue_len" => assert!(
                matches!(v.view(), ReprView::Int(0)),
                "no pending messages -> {{message_queue_len, 0}}, got {result:?}"
            ),
            // current_function: a well-formed `{M, F, A}` of the parked frame.
            "current_function" => assert!(
                matches!(v.view(), ReprView::Tuple(t) if t.len() == 3),
                "current_function -> {{M, F, A}} 3-tuple, got {result:?}"
            ),
            // current_stacktrace: a proper list (possibly empty) of frames --
            // well-formed, not the wedge.
            "current_stacktrace" => assert!(
                matches!(v.view(), ReprView::Nil | ReprView::Cons(_, _)),
                "current_stacktrace -> a list, got {result:?}"
            ),
            _ => unreachable!(),
        }

        // The target must STILL be parked: serving the snapshot off-slot must
        // not have woken or resumed it (K1 -- only its trap may resume it).
        assert_eq!(
            sched.test_with_resident(&receiver, |p| p.status.clone()),
            Some(ProcessStatus::TrapWaiting),
            "serving introspection off-slot must NOT wake the trap-parked target"
        );
    }

    let current = sched
        .acquire_current_dispatch_module(&probe_module_name)
        .expect("the retained probe generation remains current");
    assert!(
        std::sync::Arc::ptr_eq(&current, &probe_module),
        "every probe must execute through the one retained current generation"
    );
    assert!(
        sched
            .code_server()
            .entry(probe_module_name.atom())
            .expect("probe module entry")
            .old_module()
            .is_none(),
        "reusing one activated probe owner must not create an old generation"
    );
}

#[test]
fn process_info_list_form_on_trap_parked_target_does_not_wedge() {
    let _g = trap_lock();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _enter = rt.enter();

    let (mut sched, receiver, _client) = setup_recv_parked();
    let target_term = Term::pid(receiver.clone());

    // The list form `process_info(Pid, [current_function, status,
    // message_queue_len])` -- the shape `etop` / `observer_backend:procs_info`
    // sweep with. Before the fix this hung on the TrapWaiting target.
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let keys = vec!["current_function", "status", "message_queue_len"];
    let key_list = keys
        .iter()
        .rev()
        .fold(Term::nil(), |acc, k| Term::cons(atom(k), acc));

    let i_atoms = AtomTable::default();
    let (i_mod, i_fun) = process_info_probe_module(&i_atoms);
    let probe = spawn_portable(
        &mut sched,
        i_mod,
        EntryPoint {
            function: i_fun,
            args: vec![target_term, key_list],
        },
    );

    let result = drive_until_exit(&mut sched, &probe, 500)
        .expect("list-form process_info on a TrapWaiting target WEDGED -- caller never resumed");

    // A proper list of `{Key, Value}` tuples in request order (ALWAYS_WRAP).
    let mut entries = Vec::new();
    let mut cur = result.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                entries.push(head.clone());
                cur = tail.clone();
            }
            other => panic!("list form must return a proper list, got {other:?}"),
        }
    }
    let got_keys: Vec<String> = entries
        .iter()
        .map(|e| key_value(e, "list entry").0)
        .collect();
    assert_eq!(
        got_keys, keys,
        "list form must preserve requested key order with ALWAYS_WRAP"
    );

    // status rides the off-slot serve as a Resolved layer-6 key -> `waiting`.
    let status_v = key_value(&entries[1], "status entry").1;
    assert!(
        matches!(status_v.view(), ReprView::Atom(a) if a.atom().as_str() == "waiting"),
        "list-form status of a TrapWaiting target -> waiting, got {result:?}"
    );

    assert_eq!(
        sched.test_with_resident(&receiver, |p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "serving the list form off-slot must NOT wake the trap-parked target"
    );
}

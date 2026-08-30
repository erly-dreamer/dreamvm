//! A7: active-mode socket delivery + port delivery into process mailboxes.
//!
//! These tests live in their own integration binary (not the lib unit tests).
//! Since Phase 2 of the per-VM isolation chain (task #39e) gave each Scheduler
//! its own `Arc<SocketDeliveryRegistry>`, the cross-scheduler-race concern
//! that previously demanded a serialising mutex is gone -- each test
//! constructs its own Scheduler and operates against its own registry.
//!
//! The socket tests feed the registry channel directly (the channel stands in
//! for the reader task); the real reader-task -> channel path against live
//! localhost sockets is covered in `dreamvm-bif-inet` and `dreamvm-bif-ssl`.
//! These tests exercise the scheduler-side drain -> convert -> deliver -> wake
//! half, plus the active-mode once/N semantics as observed end-to-end.
//!
//! The port test opens a real `/bin/echo` port through the scheduler's
//! `PortTable` and asserts the previously-uncalled `drain_port_messages` now
//! delivers `{Port, {data, _}}` into the owner mailbox.

use std::sync::mpsc::channel;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, ModuleValue, Operand, PortableModuleAtomImage,
    Register,
};
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_resources::socket_delivery::{ActiveMode, SocketKind, SocketMessage};
use dreamvm_sched::{EntryPoint, Scheduler};
use dreamvm_term::{AtomIndex, Pid, ReprOwned, ReprView, Term};

/// Build a "return a constant" module so the scheduler has a runnable process
/// to slot (driving the per-slot async-IO drain).
fn trivial_module(
    scheduler: &mut Scheduler,
    name: &str,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    let module_atom: erly_symbols::Atom = name.parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "run".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let name_idx = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let func_idx = scheduler.atom_table().intern("run").unwrap();
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Small(1))),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
    let module = DreamModule::with_defaults(
        atom_image,
        name_idx,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact worker owner");
    (module, func_idx)
}

/// Build a tight infinite-loop module (used as a never-exiting spinner that
/// keeps the scheduler slotting while async IO drains). `Label(1); CallOnly
/// Label(1)` is the self tail call `run() -> run().` compiles to; reductions
/// are charged per call, so the tail call is what ends each slot on the
/// reduction boundary rather than on the interpreter's step-count safety valve.
fn spinner_module(
    scheduler: &mut Scheduler,
    name: &str,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    let module_atom: erly_symbols::Atom = name.parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "run".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let name_idx = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let func_idx = scheduler.atom_table().intern("run").unwrap();
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallOnly {
            arity: 0,
            label: Label(1),
        },
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        name_idx,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact spinner owner");
    (module, func_idx)
}

fn scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new())
}

/// Drive the scheduler until the owner mailbox is non-empty or a generous
/// wall-clock budget expires.
///
/// The real-port delivery tests spawn an actual OS process (`/bin/echo`,
/// `/bin/sh`, `/bin/true`) whose stdout is read by a tokio reader task and
/// funnelled through a channel into the per-slot port drain. Under a
/// full-workspace parallel test run -- dozens of competing process spawns and
/// CPU contention -- that pipeline (fork/exec + pipe read + tokio task wakeup +
/// channel hand-off) can take well past the old fixed `sleep(150ms)` window,
/// and the old tight `for _ in 0..50 { run_one() }` follow-up burned through 50
/// slots in microseconds with no backoff. So the owner could still be empty
/// when the assertion ran -- a transient-timing flake.
///
/// This poll-with-backoff keeps slotting (the spinner needs `run_one` to keep
/// the per-slot drain firing) and yields between passes so the reader task gets
/// CPU, returning the moment the message lands. It stays intent-preserving: if
/// the message genuinely never arrives, the budget expires and the caller's
/// `.expect(...)` on the message still fails -- only the staggered delivery is
/// tolerated, not a real miss.
fn pump_until_owner_mail(sched: &mut Scheduler, owner: &Pid) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        sched.run_one();
        let got = sched
            .test_with_resident(owner, |p| !p.inbox.message_is_empty())
            .unwrap_or(false);
        if got || std::time::Instant::now() >= deadline {
            return;
        }
        // Yield so the tokio reader task and the OS pipe make progress; the
        // spinner re-enters run_one on the next pass.
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

fn admit_waiting_owner(sched: &mut Scheduler, trap_exit: bool) -> Pid {
    let owner = sched.test_admit_resident(SpawnOpts::default());
    sched
        .test_with_resident_mut_rescheduled(&owner, |process| {
            process.flags.trap_exit = trap_exit;
            process.status = ProcessStatus::Waiting;
        })
        .expect("owner live");
    owner
}

fn byte_list_to_vec(term: &Term) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cur = term.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return out,
            ReprOwned::Cons(head, tail) => {
                let ReprOwned::Int(byte) = head.into_repr_owned() else {
                    panic!("payload element must be an integer byte");
                };
                assert!(
                    (0..=255).contains(&byte),
                    "payload byte out of range: {byte}"
                );
                out.push(byte as u8);
                cur = tail;
            }
            other => panic!("payload must be a proper byte list, got {other:?}"),
        }
    }
}

#[test]
fn active_socket_data_delivered_as_tcp_tuple_and_wakes_owner() {
    let mut sched = scheduler();

    // Owner parked in Waiting (as if blocked in a receive).
    let owner = admit_waiting_owner(&mut sched, false);

    // Register + arm an active:once socket owned by `owner`.
    let socket_term = Term::atom(erly_symbols::Atom::from_utf8(b"sock_a").expect("atom"));
    let (tx, rx) = channel();
    let reg = sched.socket_delivery_registry();
    let id = reg
        .register(owner.clone(), socket_term, SocketKind::Tcp)
        .expect("VM-local owner must register");
    reg.arm(id, ActiveMode::Once, owner.clone(), Some(rx));
    tx.send(SocketMessage::Data(b"ping".to_vec())).unwrap();

    // A trivial worker keeps run() slotting so the drain runs.
    let (module, func) = trivial_module(&mut sched, "worker");
    sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let _ = sched.run();

    let (msg, status) = sched
        .test_with_resident(&owner, |proc| {
            (
                proc.inbox
                    .peek_all()
                    .into_iter()
                    .next()
                    .expect("owner must receive {tcp, Socket, Data}"),
                proc.status.clone(),
            )
        })
        .expect("owner live");
    match msg.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => {
            assert!(
                matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "tcp"),
                "element 0 must be the atom `tcp`"
            );
            assert!(
                matches!(elems[2].view(), ReprView::Binary(b) if b == b"ping"),
                "element 2 must be the payload binary"
            );
        }
        other => panic!("expected {{tcp, Socket, <<\"ping\">>}}, got {other:?}"),
    }
    assert_ne!(
        status,
        ProcessStatus::Waiting,
        "a delivered socket message must wake the parked owner"
    );

    reg.deregister(id);
}

#[test]
fn active_once_delivers_exactly_one_then_reverts_to_passive() {
    let mut sched = scheduler();

    let owner = admit_waiting_owner(&mut sched, false);

    let socket_term = Term::atom(erly_symbols::Atom::from_utf8(b"sock_b").expect("atom"));
    let (tx, rx) = channel();
    let reg = sched.socket_delivery_registry();
    let id = reg
        .register(owner.clone(), socket_term, SocketKind::Tcp)
        .expect("VM-local owner must register");
    reg.arm(id, ActiveMode::Once, owner.clone(), Some(rx));
    tx.send(SocketMessage::Data(b"a".to_vec())).unwrap();
    tx.send(SocketMessage::Data(b"b".to_vec())).unwrap();

    let (module, func) = trivial_module(&mut sched, "worker");
    sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let _ = sched.run();

    assert_eq!(
        sched
            .test_with_resident(&owner, |proc| proc.inbox.message_len())
            .expect("owner live"),
        1,
        "active:once delivers exactly one; the second buffered message stays passive"
    );

    reg.deregister(id);
}

#[test]
fn active_multi_emits_passive_after_n_messages() {
    let mut sched = scheduler();

    let owner = admit_waiting_owner(&mut sched, false);

    let socket_term = Term::atom(erly_symbols::Atom::from_utf8(b"sock_c").expect("atom"));
    let (tx, rx) = channel();
    let reg = sched.socket_delivery_registry();
    let id = reg
        .register(owner.clone(), socket_term, SocketKind::Tcp)
        .expect("VM-local owner must register");
    reg.arm(id, ActiveMode::Multi(2), owner.clone(), Some(rx));
    tx.send(SocketMessage::Data(b"1".to_vec())).unwrap();
    tx.send(SocketMessage::Data(b"2".to_vec())).unwrap();
    tx.send(SocketMessage::Data(b"3".to_vec())).unwrap();

    let (module, func) = trivial_module(&mut sched, "worker");
    sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let _ = sched.run();

    let msgs = sched
        .test_with_resident(&owner, |proc| proc.inbox.peek_all())
        .expect("owner live");
    // Two {tcp, S, Data} then one {tcp_passive, S}; the third data stays buffered.
    assert_eq!(
        msgs.len(),
        3,
        "active:2 delivers 2 data + 1 passive notice, got {msgs:?}"
    );
    assert!(
        matches!(msgs[2].view(), ReprView::Tuple(e) if e.len() == 2
            && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "tcp_passive")),
        "third message must be {{tcp_passive, Socket}}, got {:?}",
        msgs[2]
    );

    reg.deregister(id);
}

#[test]
fn closed_delivered_as_tcp_closed_tuple() {
    let mut sched = scheduler();

    let owner = admit_waiting_owner(&mut sched, false);

    let socket_term = Term::atom(erly_symbols::Atom::from_utf8(b"sock_d").expect("atom"));
    let (tx, rx) = channel();
    let reg = sched.socket_delivery_registry();
    let id = reg
        .register(owner.clone(), socket_term, SocketKind::Tcp)
        .expect("VM-local owner must register");
    reg.arm(id, ActiveMode::True, owner.clone(), Some(rx));
    tx.send(SocketMessage::Closed).unwrap();

    let (module, func) = trivial_module(&mut sched, "worker");
    sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let _ = sched.run();

    let msg = sched
        .test_with_resident(&owner, |proc| {
            proc.inbox
                .peek_all()
                .into_iter()
                .next()
                .expect("owner must receive {tcp_closed, Socket}")
        })
        .expect("owner live");
    assert!(
        matches!(msg.view(), ReprView::Tuple(e) if e.len() == 2
            && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "tcp_closed")),
        "expected {{tcp_closed, Socket}}, got {msg:?}"
    );

    reg.deregister(id);
}

#[test]
fn ssl_socket_data_delivered_as_ssl_tuple() {
    let mut sched = scheduler();

    let owner = admit_waiting_owner(&mut sched, false);

    let socket_term = Term::atom(erly_symbols::Atom::from_utf8(b"sock_e").expect("atom"));
    let (tx, rx) = channel();
    let reg = sched.socket_delivery_registry();
    let id = reg
        .register(owner.clone(), socket_term, SocketKind::Ssl)
        .expect("VM-local owner must register");
    reg.arm(id, ActiveMode::Once, owner.clone(), Some(rx));
    tx.send(SocketMessage::Data(b"tls".to_vec())).unwrap();

    let (module, func) = trivial_module(&mut sched, "worker");
    sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let _ = sched.run();

    let msg = sched
        .test_with_resident(&owner, |proc| {
            proc.inbox
                .peek_all()
                .into_iter()
                .next()
                .expect("owner must receive {ssl, Socket, Data}")
        })
        .expect("owner live");
    assert!(
        matches!(msg.view(), ReprView::Tuple(e) if e.len() == 3
            && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ssl")
            && matches!(e[2].view(), ReprView::Binary(b) if b == b"tls")),
        "expected {{ssl, Socket, <<\"tls\">>}}, got {msg:?}"
    );

    reg.deregister(id);
}

/// A real `/bin/echo` port: opening it through the scheduler's `PortTable` and
/// driving slots must deliver `{Port, {data, <<"pong\n">>}}` into the owner's
/// mailbox, proving the previously-uncalled `drain_port_messages` is wired.
#[test]
fn port_stdout_delivered_to_owner_mailbox() {
    use dreamvm_port::PortConfig;

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let _guard = rt.enter();

    let mut sched = scheduler();

    let owner = admit_waiting_owner(&mut sched, false);

    let cfg = PortConfig {
        program: "/bin/echo".to_string(),
        args: vec!["pong".to_string()],
        binary_mode: true,
        ..Default::default()
    };
    let handle = tokio::runtime::Handle::current();
    sched
        .port_table_mut()
        .open_port(&cfg, owner.clone(), &handle)
        .expect("open /bin/echo port");

    // A spinner keeps run_one slotting while the reader task fills the channel.
    let (module, func) = spinner_module(&mut sched, "spinner");
    let spinner = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    pump_until_owner_mail(&mut sched, &owner);

    let data_msg = sched
        .test_with_resident(&owner, |proc| {
            proc.inbox.peek_all().into_iter().find(|m| {
                matches!(m.view(), ReprView::Tuple(e) if e.len() == 2
                    && matches!(e[1].view(), ReprView::Tuple(inner) if inner.len() == 2
                        && matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "data")))
            })
        })
        .expect("owner live");
    let data_msg = data_msg.expect("owner must receive a {Port, {data, _}} message");
    if let ReprView::Tuple(e) = data_msg.view() {
        assert!(
            matches!(e[0].view(), ReprView::Port(_)),
            "element 0 must be the Port"
        );
        if let ReprView::Tuple(inner) = e[1].view() {
            assert!(
                matches!(inner[1].view(), ReprView::Binary(b) if b == b"pong\n"),
                "data payload must be `pong\\n`"
            );
        }
    }

    // Stop the spinner so the process exits cleanly.
    sched.terminate_process(&spinner, ExitReason::Normal);
}

/// A line-mode (`{line, L}`) port delivers `{Port, {data, {eol, Line}}}` into
/// the owner mailbox -- the full scheduler-path proof of the eol/noeol wrap.
///
/// OTP 29.0.5: `open_port({spawn, "printf 'hi\\n'"}, [{line,80}, binary])`
/// delivers `{P, {data, {eol, <<"hi">>}}}`.
/// OTP: `erts/emulator/beam/io.c` `deliver_read_message` line-buffer path.
#[test]
fn port_line_mode_delivers_eol_wrapped_data() {
    use dreamvm_port::{PacketMode, PortConfig};

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let _guard = rt.enter();

    let mut sched = scheduler();

    let owner = admit_waiting_owner(&mut sched, false);

    let cfg = PortConfig {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), "printf 'hi\\n'".to_string()],
        binary_mode: true,
        packet: PacketMode::Line(80),
        eof: true,
        ..Default::default()
    };
    let handle = tokio::runtime::Handle::current();
    sched
        .port_table_mut()
        .open_port(&cfg, owner.clone(), &handle)
        .expect("open line-mode port");

    let (module, func) = spinner_module(&mut sched, "spinner_line_mode");
    let spinner = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    pump_until_owner_mail(&mut sched, &owner);

    let data_msg = sched
        .test_with_resident(&owner, |proc| {
            proc.inbox.peek_all().into_iter().find(|m| {
                matches!(m.view(), ReprView::Tuple(e) if e.len() == 2
                    && matches!(e[1].view(), ReprView::Tuple(inner) if inner.len() == 2
                        && matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "data")))
            })
        })
        .expect("owner live");
    let data_msg = data_msg.expect("owner must receive a {Port, {data, _}} message");
    // Full shape must be {Port, {data, {eol, <<"hi">>}}}.
    let ReprView::Tuple(e) = data_msg.view() else {
        panic!("outer must be a 2-tuple");
    };
    assert!(
        matches!(e[0].view(), ReprView::Port(_)),
        "element 0 is the Port"
    );
    let ReprView::Tuple(inner) = e[1].view() else {
        panic!("inner must be {{data, _}}");
    };
    let ReprView::Tuple(line) = inner[1].view() else {
        panic!("line-mode payload must be a {{eol|noeol, Line}} 2-tuple, not bare data");
    };
    assert_eq!(line.len(), 2, "line payload must be a 2-tuple");
    assert!(
        matches!(line[0].view(), ReprView::Atom(a) if a.atom().as_str() == "eol"),
        "complete line must be tagged `eol`"
    );
    assert!(
        matches!(line[1].view(), ReprView::Binary(b) if b == b"hi"),
        "line payload must be the newline-stripped bytes `hi`"
    );

    sched.terminate_process(&spinner, ExitReason::Normal);
}

/// A real `/bin/echo` port in the default non-binary mode delivers a byte list.
#[test]
fn port_stdout_default_mode_delivered_as_byte_list() {
    use dreamvm_port::PortConfig;

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let _guard = rt.enter();

    let mut sched = scheduler();

    let owner = admit_waiting_owner(&mut sched, true);

    let cfg = PortConfig {
        program: "/bin/echo".to_string(),
        args: vec!["pong".to_string()],
        exit_status: true,
        ..Default::default()
    };
    let handle = tokio::runtime::Handle::current();
    sched
        .port_table_mut()
        .open_port(&cfg, owner.clone(), &handle)
        .expect("open /bin/echo port");

    let (module, func) = spinner_module(&mut sched, "spinner_list_mode");
    let spinner = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    pump_until_owner_mail(&mut sched, &owner);

    let data_msg = sched
        .test_with_resident(&owner, |proc| {
            proc.inbox.peek_all().into_iter().find(|m| {
                matches!(m.view(), ReprView::Tuple(e) if e.len() == 2
                    && matches!(e[1].view(), ReprView::Tuple(inner) if inner.len() == 2
                        && matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "data")))
            })
        })
        .expect("owner live");
    let data_msg = data_msg.expect("owner must receive a {Port, {data, _}} message");
    if let ReprView::Tuple(e) = data_msg.view() {
        assert!(
            matches!(e[0].view(), ReprView::Port(_)),
            "element 0 must be the Port"
        );
        if let ReprView::Tuple(inner) = e[1].view() {
            assert_eq!(byte_list_to_vec(&inner[1]), b"pong\n");
        }
    }

    sched.terminate_process(&spinner, ExitReason::Normal);
}

/// Natural child EOF on a plain port (no `exit_status`, no `eof` option) must
/// deliver the OTP-faithful default port-exit signal to the owner.
///
/// OTP probe (29.0.5): a trapping owner spawning a port whose child exits
/// immediately (`/bin/true`) receives `{'EXIT', Port, normal}`. OTP source:
/// `erts/emulator/beam/io.c` `driver_failure_eof` -> `driver_failure_term(ix,
/// NIL, 1)` -> (no SOFT_EOF) `erts_deliver_port_exit(prt, prt->common.id,
/// am_normal, 0, 0)`.
#[test]
fn natural_child_eof_delivers_exit_signal_to_trapping_owner() {
    use dreamvm_port::PortConfig;

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let _guard = rt.enter();

    let mut sched = scheduler();

    // A trapping owner, parked in a receive.
    let owner = admit_waiting_owner(&mut sched, true);

    // `/bin/true` exits immediately: stdout hits EOF and the child reaps with
    // status 0. No `exit_status`, no `eof` -- the default exit-signal path.
    let cfg = PortConfig {
        program: "/bin/true".to_string(),
        binary_mode: true,
        ..Default::default()
    };
    let handle = tokio::runtime::Handle::current();
    let port = sched
        .port_table_mut()
        .open_port(&cfg, owner.clone(), &handle)
        .expect("open /bin/true port");
    let port_name = sched
        .atom_table()
        .intern("natural_eof_port")
        .expect("intern port name");
    sched
        .test_with_resident_ops(|residents| {
            residents.register_port(port_name.clone(), port.clone())
        })
        .expect("register live port");

    // A spinner keeps run_one slotting while the reader task observes EOF.
    let (module, func) = spinner_module(&mut sched, "spinner_eof");
    let spinner = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    pump_until_owner_mail(&mut sched, &owner);

    let exit_msg = sched
        .test_with_resident(&owner, |proc| {
            proc.inbox.peek_all().into_iter().find(|m| {
                matches!(m.view(), ReprView::Tuple(e) if e.len() == 3
                    && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "EXIT"))
            })
        })
        .expect("owner live");
    let exit_msg = exit_msg.expect("trapping owner must receive {'EXIT', Port, normal}");
    if let ReprView::Tuple(e) = exit_msg.view() {
        assert!(
            matches!(e[1].view(), ReprView::Port(p) if p == &port),
            "element 1 must be the dying Port, got {:?}",
            e[1]
        );
        assert!(
            matches!(e[2].view(), ReprView::Atom(a) if a.atom().as_str() == "normal"),
            "natural EOF exit reason must be `normal`, got {:?}",
            e[2]
        );
    }

    // The terminated port must be removed from the table (OTP terminates the
    // port on EOF; it does not linger).
    assert!(
        !sched.port_table_mut().port_ids().any(|id| id == port),
        "the EOF'd port must be removed from the port table"
    );
    assert_eq!(
        sched.test_with_resident_ops(|residents| residents.whereis_name(&port_name)),
        None,
        "natural EOF must release the port's registered name"
    );

    sched.terminate_process(&spinner, ExitReason::Normal);
}

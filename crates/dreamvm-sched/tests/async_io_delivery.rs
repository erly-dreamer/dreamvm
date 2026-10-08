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
//! localhost sockets is covered in `dreamvm-bif-inet`.
//! These tests exercise the scheduler-side drain -> convert -> deliver -> wake
//! half, plus the active-mode once/N semantics as observed end-to-end.
//!
//! The port test opens a real `/bin/echo` port through the scheduler's
//! `PortTable` and asserts the previously-uncalled `drain_port_messages` now
//! delivers `{Port, {data, _}}` into the owner mailbox.

use erly_etf::Term;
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
use dreamvm_term::{AtomIndex, Pid};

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
    Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock")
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

// Socket handles are native resources, so project only the public payload
// roles through ETF after validating the exact resource-shaped socket role.
fn project_delivery(message: dreamvm_term::OwnedTerm) -> Term {
    if let Ok(value) = dreamvm_etf::owned_to_etf(message.clone()) {
        return value;
    }
    let root = dreamvm_term::OwnedTermRolePath::root();
    let field = |index| root.tuple_field(index).expect("socket tuple field path");
    let selected = message
        .clone()
        .select_same_backing_roles(vec![field(0), field(1)].into_boxed_slice())
        .unwrap_or_else(|_| panic!("socket delivery must have tag and resource roles"));
    let mut roles = selected.into_roles().into_iter();
    let tag = dreamvm_etf::owned_to_etf(roles.next().expect("tag role")).expect("socket tag");
    assert!(
        roles
            .next()
            .expect("socket role")
            .as_resource_ref()
            .expect("qualified socket resource")
            .is_some()
    );
    let has_payload = match &tag {
        Term::Atom(atom) if matches!(atom.as_str(), "tcp" | "ssl") => true,
        Term::Atom(atom)
            if matches!(
                atom.as_str(),
                "tcp_closed" | "ssl_closed" | "tcp_passive" | "ssl_passive"
            ) =>
        {
            false
        }
        other => panic!("unexpected socket delivery tag: {other:?}"),
    };
    let mut fields = vec![tag, Term::Nil];
    match message.select_same_backing_roles(vec![field(2)].into_boxed_slice()) {
        Ok(payload) => {
            assert!(
                has_payload,
                "closed or passive notice must have exactly two fields"
            );
            let payload = payload.into_roles().pop().expect("payload role");
            fields.push(dreamvm_etf::owned_to_etf(payload).expect("socket payload"));
        }
        Err(failure)
            if !has_payload
                && failure.rejection
                    == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath => {}
        Err(failure) => panic!("socket payload projection failed: {:?}", failure.rejection),
    }
    Term::Tuple(fields)
}

fn take_messages(sched: &mut Scheduler, owner: &Pid) -> Vec<Term> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    take_messages_until(sched, owner, deadline)
}

fn take_messages_until(
    sched: &mut Scheduler,
    owner: &Pid,
    deadline: std::time::Instant,
) -> Vec<Term> {
    let mut messages = Vec::new();
    loop {
        match sched.test_take_mailbox_message(owner) {
            Ok(Some(message)) => messages.push(project_delivery(message)),
            Ok(None) => return messages,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "selected mailbox detach exceeded the delivery budget"
                );
                let _ = sched.run_one();
            }
            Err(error) => panic!("selected mailbox detach failed: {error:?}"),
        }
    }
}

fn byte_list_to_vec(term: &Term) -> Vec<u8> {
    let Term::List { elements, tail } = term else {
        panic!("payload must be a byte list");
    };
    assert!(matches!(tail.as_ref(), Term::Nil));
    elements
        .iter()
        .map(|item| match item {
            Term::SmallInteger(byte) => *byte,
            Term::Integer(byte) => u8::try_from(*byte).expect("payload byte range"),
            other => panic!("payload element must be a byte: {other:?}"),
        })
        .collect()
}

#[test]
fn active_socket_data_delivered_as_tcp_tuple_and_wakes_owner() {
    let mut sched = scheduler();

    // Owner parked in Waiting (as if blocked in a receive).
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "selected_send_destinations",
    ))
    .expect("parse receive fixture");
    let module = dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
        .expect("lower receive fixture");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate receive owner");
    let function = sched
        .atom_table()
        .intern("receive_one")
        .expect("receive entry");
    let owner = sched.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        let _ = sched.run_one();
    }
    assert_eq!(
        sched.test_with_resident(&owner, |process| process.status.clone()),
        Some(ProcessStatus::Waiting)
    );

    // Register + arm an active:once socket owned by `owner`.
    let socket_term = dreamvm_resources::Resource::new_unregistered(()).as_resource_ref();
    let (tx, rx) = channel();
    let reg = sched.socket_delivery_registry();
    let id = reg
        .register(owner.clone(), socket_term, SocketKind::Tcp)
        .expect("VM-local owner must register");
    reg.arm(id, ActiveMode::Once, owner.clone(), Some(rx));
    tx.send(SocketMessage::Data(b"ping".to_vec())).unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let msg = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "BEAM receiver did not complete within delivery budget"
        );
        match sched.run_one() {
            dreamvm_sched::RunResult::Exited(pid, _, value) if pid == owner => {
                break project_delivery(value);
            }
            dreamvm_sched::RunResult::Exception(pid, error) => {
                panic!("receive owner or peer {pid:?} raised {error:?}")
            }
            _ => {}
        }
    };
    match &msg {
        Term::Tuple(elems) if elems.len() == 3 => {
            assert!(
                matches!(&elems[0], Term::Atom(a) if a.as_str() == "tcp"),
                "element 0 must be the atom `tcp`"
            );
            assert!(
                matches!(&elems[2], Term::Binary(b) if b == b"ping"),
                "element 2 must be the payload binary"
            );
        }
        other => panic!("expected {{tcp, Socket, <<\"ping\">>}}, got {other:?}"),
    }
    assert!(
        !sched.test_contains_resident(&owner),
        "real receive must complete owner exit"
    );

    reg.deregister(id);
}

#[test]
fn active_once_delivers_exactly_one_then_reverts_to_passive() {
    let mut sched = scheduler();

    let owner = admit_waiting_owner(&mut sched, false);

    let socket_term = dreamvm_resources::Resource::new_unregistered(()).as_resource_ref();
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

    let socket_term = dreamvm_resources::Resource::new_unregistered(()).as_resource_ref();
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
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let _ = sched.run_one();
        let count = sched
            .test_with_resident(&owner, |process| process.inbox.message_len())
            .expect("owner live");
        if count >= 3 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "active:2 deferred deliveries did not settle within arrival budget: {:?}",
            sched.test_with_resident(&owner, |process| (
                process.status.clone(),
                process.inbox.message_len(),
                process.has_pending_signals(),
                process.has_deferred_message_builders()
            ))
        );
    }
    let msgs = take_messages_until(&mut sched, &owner, deadline);
    // Two {tcp, S, Data} then one {tcp_passive, S}; the third data stays buffered.
    assert_eq!(
        msgs.len(),
        3,
        "active:2 delivers 2 data + 1 passive notice, got {msgs:?}"
    );
    assert!(
        matches!(&msgs[2], Term::Tuple(e) if e.len() == 2
            && matches!(&e[0], Term::Atom(a) if a.as_str() == "tcp_passive")),
        "third message must be {{tcp_passive, Socket}}, got {:?}",
        msgs[2]
    );

    reg.deregister(id);
}

#[test]
fn closed_delivered_as_tcp_closed_tuple() {
    let mut sched = scheduler();

    let owner = admit_waiting_owner(&mut sched, false);

    let socket_term = dreamvm_resources::Resource::new_unregistered(()).as_resource_ref();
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

    let msg = take_messages(&mut sched, &owner)
        .into_iter()
        .next()
        .expect("owner must receive socket message");
    assert!(
        matches!(&msg, Term::Tuple(e) if e.len() == 2
            && matches!(&e[0], Term::Atom(a) if a.as_str() == "tcp_closed")),
        "expected {{tcp_closed, Socket}}, got {msg:?}"
    );

    reg.deregister(id);
}

#[test]
fn ssl_socket_data_delivered_as_ssl_tuple() {
    let mut sched = scheduler();

    let owner = admit_waiting_owner(&mut sched, false);

    let socket_term = dreamvm_resources::Resource::new_unregistered(()).as_resource_ref();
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

    let msg = take_messages(&mut sched, &owner)
        .into_iter()
        .next()
        .expect("owner must receive socket message");
    assert!(
        matches!(&msg, Term::Tuple(e) if e.len() == 3
            && matches!(&e[0], Term::Atom(a) if a.as_str() == "ssl")
            && matches!(&e[2], Term::Binary(b) if b == b"tls")),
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

    let data_msg = take_messages(&mut sched, &owner).into_iter().find(|m| {
        matches!(&m, Term::Tuple(e) if e.len() == 2
                    && matches!(&e[1], Term::Tuple(inner) if inner.len() == 2
                        && matches!(&inner[0], Term::Atom(a) if a.as_str() == "data")))
    });
    let data_msg = data_msg.expect("owner must receive a {Port, {data, _}} message");
    if let Term::Tuple(e) = &data_msg {
        assert!(matches!(&e[0], Term::Port(_)), "element 0 must be the Port");
        if let Term::Tuple(inner) = &e[1] {
            assert!(
                matches!(&inner[1], Term::Binary(b) if b == b"pong\n"),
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

    let data_msg = take_messages(&mut sched, &owner).into_iter().find(|m| {
        matches!(&m, Term::Tuple(e) if e.len() == 2
                    && matches!(&e[1], Term::Tuple(inner) if inner.len() == 2
                        && matches!(&inner[0], Term::Atom(a) if a.as_str() == "data")))
    });
    let data_msg = data_msg.expect("owner must receive a {Port, {data, _}} message");
    // Full shape must be {Port, {data, {eol, <<"hi">>}}}.
    let Term::Tuple(e) = &data_msg else {
        panic!("outer must be a 2-tuple");
    };
    assert!(matches!(&e[0], Term::Port(_)), "element 0 is the Port");
    let Term::Tuple(inner) = &e[1] else {
        panic!("inner must be {{data, _}}");
    };
    let Term::Tuple(line) = &inner[1] else {
        panic!("line-mode payload must be a {{eol|noeol, Line}} 2-tuple, not bare data");
    };
    assert_eq!(line.len(), 2, "line payload must be a 2-tuple");
    assert!(
        matches!(&line[0], Term::Atom(a) if a.as_str() == "eol"),
        "complete line must be tagged `eol`"
    );
    assert!(
        matches!(&line[1], Term::Binary(b) if b == b"hi"),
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

    let data_msg = take_messages(&mut sched, &owner).into_iter().find(|m| {
        matches!(&m, Term::Tuple(e) if e.len() == 2
                    && matches!(&e[1], Term::Tuple(inner) if inner.len() == 2
                        && matches!(&inner[0], Term::Atom(a) if a.as_str() == "data")))
    });
    let data_msg = data_msg.expect("owner must receive a {Port, {data, _}} message");
    if let Term::Tuple(e) = &data_msg {
        assert!(matches!(&e[0], Term::Port(_)), "element 0 must be the Port");
        if let Term::Tuple(inner) = &e[1] {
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

    let exit_msg = take_messages(&mut sched, &owner).into_iter().find(|m| {
        matches!(&m, Term::Tuple(e) if e.len() == 3
                    && matches!(&e[0], Term::Atom(a) if a.as_str() == "EXIT"))
    });
    let exit_msg = exit_msg.expect("trapping owner must receive {'EXIT', Port, normal}");
    if let Term::Tuple(e) = &exit_msg {
        assert!(
            matches!(&e[1], Term::Port(p) if p == &port.to_erly()),
            "element 1 must be the dying Port, got {:?}",
            e[1]
        );
        assert!(
            matches!(&e[2], Term::Atom(a) if a.as_str() == "normal"),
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

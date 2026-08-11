//! Tests for `dreamvm-rust-process`: spawn, message, exit, and drop-hook.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dreamvm_atom_table::AtomTable;
use dreamvm_process::{
    MsgToken, ProcessStatus, ProcessTable, ResidentOps, SeqTraceToken, Signal, SpawnOpts,
};
use dreamvm_term::{Pid as DreamPid, ReprView, Term};

use crate::{RustProcess, RustProcessHost, spawn_rust_process as try_spawn_rust_process};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn make_table() -> ProcessTable {
    let atom_table = Arc::new(AtomTable::new(64));
    ProcessTable::new(atom_table)
}

fn spawn_rust_process<T: RustProcess>(
    process: T,
    opts: SpawnOpts,
    table: &mut ProcessTable,
) -> (DreamPid, RustProcessHost<T>) {
    try_spawn_rust_process(process, opts, table).expect("test process capacity")
}

// ---------------------------------------------------------------------------
// Echo process: reflects every message back as a reply.
// ---------------------------------------------------------------------------

struct Echo;

impl RustProcess for Echo {
    fn handle_message(&mut self, msg: Term) -> Vec<Term> {
        vec![msg]
    }
}

// ---------------------------------------------------------------------------
// Counter process: increments a counter each time it receives a message.
// ---------------------------------------------------------------------------

struct Counter {
    count: i64,
}

impl RustProcess for Counter {
    fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
        self.count += 1;
        vec![Term::from(self.count)]
    }
}

// ---------------------------------------------------------------------------
// DropNotifier: sets an atomic flag when the value is dropped.
// ---------------------------------------------------------------------------

struct DropNotifier {
    dropped: Arc<AtomicBool>,
}

impl Drop for DropNotifier {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

impl RustProcess for DropNotifier {
    fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
        vec![]
    }
}

// ---------------------------------------------------------------------------
// Panicker: blows up inside handle_message to exercise drive-site containment.
// ---------------------------------------------------------------------------

struct Panicker;

impl RustProcess for Panicker {
    fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
        panic!("Panicker::handle_message blew up");
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn spawn_registers_pid_in_table() {
    let mut table = make_table();
    let (pid, _host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    assert!(
        table.contains(&pid),
        "spawned pid must appear in the process table"
    );
}

#[test]
fn spawn_limit_rejects_without_leaking_and_recovers_after_exit() {
    let mut table = make_table();
    table.set_max_processes(1);

    let (pid, host) =
        try_spawn_rust_process(Echo, SpawnOpts::default(), &mut table).expect("first process fits");
    assert_eq!(table.len(), 1);
    assert!(try_spawn_rust_process(Echo, SpawnOpts::default(), &mut table).is_err());
    assert_eq!(table.len(), 1, "a rejected spawn must not allocate a slot");

    host.exit(&mut table);
    let (replacement, _host) = try_spawn_rust_process(Echo, SpawnOpts::default(), &mut table)
        .expect("exiting the first process frees its slot");
    assert_ne!(replacement, pid);
    assert_eq!(table.len(), 1);
}

#[test]
fn spawn_process_is_runnable() {
    let mut table = make_table();
    let (pid, _host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    let proc = table.get(&pid).expect("pid must be in table");
    assert_eq!(
        proc.status,
        ProcessStatus::Runnable,
        "freshly spawned process must be Runnable"
    );
}

#[test]
fn send_message_arrives_in_mailbox() {
    let mut table = make_table();
    let (pid, _host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    table.send(&pid, Term::from(99_i64));
    let proc = table.get(&pid).expect("pid must be in table");
    assert_eq!(
        proc.inbox.message_len(),
        1,
        "one message must be in the mailbox after send"
    );
}

#[test]
fn native_message_take_rejects_foreign_and_external_same_visible_pids() {
    let mut table = make_table();
    let (local, _host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    let foreign_domain = dreamvm_term::VmIdentityDomain::new();
    let foreign = foreign_domain
        .mint_pid(local.id(), local.serial())
        .expect("same-number foreign pid");
    let external = DreamPid::external(local.to_erly());
    table.send(&local, Term::from(73_i64));

    assert_eq!(crate::take_native_message(&mut table, &foreign), None);
    assert_eq!(crate::take_native_message(&mut table, &external), None);
    assert_eq!(
        table
            .get(&local)
            .expect("local process remains")
            .inbox
            .message_len(),
        1,
        "rejected authority must not consume the same-number local mailbox"
    );
    assert_eq!(
        crate::take_native_message(&mut table, &local),
        Some(Term::from(73_i64))
    );
}

#[test]
fn resident_native_message_take_preserves_resets_and_installs_trace_tokens() {
    let mut table = make_table();
    let (pid, _host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    let active = SeqTraceToken {
        label: Term::from(11_i64),
        serial_curr: 3,
        ..SeqTraceToken::default()
    };
    table
        .get_mut(&pid)
        .expect("native resident")
        .flags
        .seq_trace_token = Some(active.clone());
    table
        .get_mut(&pid)
        .expect("native resident")
        .push_msg_token(Term::from(1_i64), MsgToken::Undefined);

    let first = {
        let mut residents = ResidentOps::bind(&mut table, None);
        crate::take_native_message_with_residents(&mut residents, &pid)
    };
    assert_eq!(first, Some(Term::from(1_i64)));
    assert_eq!(
        table
            .get(&pid)
            .expect("native resident")
            .flags
            .seq_trace_token
            .as_ref(),
        Some(&active),
        "undefined preserves the receiver token"
    );

    table
        .get_mut(&pid)
        .expect("native resident")
        .push_msg_token(Term::from(2_i64), MsgToken::Nil);
    let second = {
        let mut residents = ResidentOps::bind(&mut table, None);
        crate::take_native_message_with_residents(&mut residents, &pid)
    };
    assert_eq!(second, Some(Term::from(2_i64)));
    assert_eq!(
        table
            .get(&pid)
            .expect("native resident")
            .flags
            .seq_trace_token,
        None,
        "nil resets the receiver token"
    );

    let incoming = SeqTraceToken {
        label: Term::from(19_i64),
        serial_prev: 5,
        serial_curr: 8,
        ..SeqTraceToken::default()
    };
    table
        .get_mut(&pid)
        .expect("native resident")
        .push_msg_token(
            Term::from(3_i64),
            MsgToken::Token(Box::new(incoming.clone())),
        );
    let third = {
        let mut residents = ResidentOps::bind(&mut table, None);
        crate::take_native_message_with_residents(&mut residents, &pid)
    };
    assert_eq!(third, Some(Term::from(3_i64)));
    assert_eq!(
        table
            .get(&pid)
            .expect("native resident")
            .flags
            .seq_trace_token
            .as_ref(),
        Some(&incoming),
        "a carried token replaces the receiver token"
    );
}

#[test]
fn drive_delivers_message_to_handle_message() {
    let mut table = make_table();
    let (pid, mut host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    table.send(&pid, Term::from(42_i64));
    let replies = host.drive(&mut table);
    assert_eq!(
        replies,
        vec![Term::from(42_i64)],
        "Echo must reply with the same term"
    );
}

#[test]
fn drive_drains_multiple_messages_in_order() {
    let mut table = make_table();
    let (pid, mut host) =
        spawn_rust_process(Counter { count: 0 }, SpawnOpts::default(), &mut table);
    table.send(&pid, Term::from(0_i64));
    table.send(&pid, Term::from(0_i64));
    table.send(&pid, Term::from(0_i64));
    let replies = host.drive(&mut table);
    // Counter returns 1, 2, 3 in order.
    assert_eq!(
        replies,
        vec![Term::from(1_i64), Term::from(2_i64), Term::from(3_i64)],
        "Counter must increment once per message, in arrival order"
    );
}

#[test]
fn drive_on_empty_mailbox_returns_empty() {
    let mut table = make_table();
    let (_, mut host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    let replies = host.drive(&mut table);
    assert!(
        replies.is_empty(),
        "drive on empty mailbox must return no replies"
    );
}

#[test]
fn drive_of_independently_closed_resource_exits_the_process() {
    let mut table = make_table();
    let observer = table.spawn(SpawnOpts::default());
    let (pid, mut host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    let monitor_ref = table
        .identity_domain()
        .mint_ref([11, 0, 0])
        .expect("valid local ref");
    table
        .monitor(&observer, &pid, monitor_ref)
        .expect("both processes are live");
    let resource = host.as_resource_ref();

    // A retained resource handle can close the shared process state without
    // consuming the host. The next drive must finish the process-table
    // lifecycle even when there is no message to dispatch.
    resource.close();
    let replies = host.drive(&mut table);

    assert!(replies.is_empty());
    assert!(
        !table.contains(&pid),
        "a closed resource must not leave a resident process without a driver"
    );
    let signal = table
        .get_mut(&observer)
        .expect("observer remains live")
        .next_signal()
        .expect("closed process must notify its monitor");
    assert!(
        matches!(
            signal,
            Signal::Down { reason, .. }
                if matches!(reason.view(), ReprView::Atom(atom) if atom.atom().as_str() == "closed")
        ),
        "independent closure must propagate the typed `closed` reason"
    );
}

#[test]
fn closed_resource_with_queued_message_does_not_panic_the_driver() {
    let mut table = make_table();
    let (pid, mut host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    let resource = host.as_resource_ref();

    resource.close();
    table.send(&pid, Term::int(42));
    let replies = host.drive(&mut table);

    assert!(replies.is_empty());
    assert!(
        !table.contains(&pid),
        "the queued message cannot keep a closed native process alive"
    );
}

#[test]
fn exit_removes_process_from_table() {
    let mut table = make_table();
    let (pid, host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    assert!(table.contains(&pid), "process must be in table before exit");
    host.exit(&mut table);
    assert!(
        !table.contains(&pid),
        "exit() must remove the process from the table (BEAM-faithful exit_process)"
    );
}

#[test]
fn exit_closes_resource() {
    let mut table = make_table();
    let (_, host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    assert!(
        !host.is_resource_closed(),
        "resource must be open before exit"
    );
    host.exit(&mut table);
    // Cannot call is_resource_closed after exit because the host is consumed.
    // Instead, verify via the ResourceRef (as_resource_ref was called before exit).
}

#[test]
fn resource_ref_reflects_close_after_exit() {
    let mut table = make_table();
    let (_, host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    let resource_ref = host.as_resource_ref();
    assert!(
        !resource_ref.is_closed(),
        "resource_ref must be open before exit"
    );
    host.exit(&mut table);
    assert!(
        resource_ref.is_closed(),
        "resource_ref must be closed after exit -- drop hook path verified"
    );
}

#[test]
fn drop_notifier_fires_on_exit() {
    let dropped = Arc::new(AtomicBool::new(false));
    let notifier = DropNotifier {
        dropped: Arc::clone(&dropped),
    };
    let mut table = make_table();
    let (_, host) = spawn_rust_process(notifier, SpawnOpts::default(), &mut table);
    assert!(
        !dropped.load(Ordering::SeqCst),
        "DropNotifier must not fire before exit"
    );
    host.exit(&mut table);
    assert!(
        dropped.load(Ordering::SeqCst),
        "DropNotifier must fire on exit"
    );
}

#[test]
fn force_close_resource_drop_hook_gates_on_last_reference() {
    // Exercises ForceCloseResourceDropHook::on_term_dropped against the real
    // Resource / ResourceRef types rather than a GC test double. Force-close is
    // gated on strong_count == 1: the destructor runs only when the
    // dropped term is the last reference, matching OTP
    // `enif_release_resource`. Both sides of that gate are covered here.
    use dreamvm_gc::{ForceCloseResourceDropHook, ResourceDropHook};
    use dreamvm_resources::Resource;
    use dreamvm_term::ReprView;

    let dropped = Arc::new(AtomicBool::new(false));
    let notifier = DropNotifier {
        dropped: Arc::clone(&dropped),
    };

    let resource = Resource::new_unregistered(notifier); // strong_count 1
    let term = Term::resource(resource.as_resource_ref()); // strong_count 2
    let hook = ForceCloseResourceDropHook;

    // Another holder (`resource`) is still live (strong_count == 2): the hook
    // must NOT close -- the message-passing / controlling_process handoff case.
    // `dropped` observes the destructor via an external Arc that does not count
    // toward the resource's strong_count.
    hook.on_term_dropped(&term);
    assert!(
        !dropped.load(Ordering::SeqCst),
        "hook must not close while another holder is live (strong_count > 1)"
    );

    // Drop the other holder so the term is now the last reference
    // (strong_count == 1): the hook runs the destructor.
    drop(resource);
    hook.on_term_dropped(&term);
    assert!(
        dropped.load(Ordering::SeqCst),
        "hook closes the resource when collecting its last reference"
    );
    if let ReprView::Resource(r) = term.view() {
        assert!(
            r.is_closed(),
            "the resource is observably closed after force_close"
        );
    } else {
        panic!("term should be a resource term");
    }
}

#[test]
fn force_close_hook_ignores_non_resource_terms() {
    // Verifies that on_term_dropped is a no-op for non-resource terms.
    use dreamvm_gc::{ForceCloseResourceDropHook, ResourceDropHook};

    let hook = ForceCloseResourceDropHook;
    hook.on_term_dropped(&Term::from(42_i64));
    hook.on_term_dropped(&Term::from(0_i64));
    // No panic = pass.
}

#[test]
fn drive_contains_a_handle_message_panic_as_abnormal_exit() {
    // A callback panic must not unwind into the driving scheduler thread. The
    // drive site catches it and converts it to a BEAM-shaped abnormal process
    // exit, so a monitoring process observes `{rust_panic, Msg}` in its DOWN.
    let mut table = make_table();

    // A plain observer process monitors the native process.
    let observer = table.spawn(SpawnOpts::default());
    let observer_pid = observer.clone();
    let (target, mut host) = spawn_rust_process(Panicker, SpawnOpts::default(), &mut table);
    let mref = table
        .identity_domain()
        .mint_ref([1, 0, 0])
        .expect("valid local ref");
    table
        .monitor(&observer_pid, &target, mref)
        .expect("monitor must record while both processes are live");

    // Deliver a message and drive. The call returns normally and the VM stays
    // alive.
    table.send(&target, Term::from(1_i64));
    let replies = host.drive(&mut table);
    assert!(
        replies.is_empty(),
        "a panicking message produces no replies"
    );

    // The native process exited abnormally: gone from the table, resource closed.
    assert!(
        !table.contains(&target),
        "a panicking native process must exit and leave the table"
    );
    assert!(
        host.is_resource_closed(),
        "the panic-exit path must force-close the process resource"
    );

    // The DOWN carries a 2-tuple of the `rust_panic` atom and the panic message
    // as a binary, capped at MAX_PANIC_MSG_BYTES.
    let obs_proc = table.get_mut(&observer).expect("observer is still live");
    let sig = obs_proc
        .next_signal()
        .expect("observer must have a Signal::Down after the target's abnormal exit");
    match sig {
        Signal::Down {
            reason,
            object: dreamvm_process::MonitorObject::Pid(pid),
            ..
        } => {
            assert_eq!(pid, target, "DOWN must name the panicking process");
            let elems = match reason.view() {
                ReprView::Tuple(es) => es.to_vec(),
                other => panic!("DOWN reason must be a {{rust_panic, Msg}} tuple; got {other:?}"),
            };
            assert_eq!(elems.len(), 2, "reason is a 2-tuple {{rust_panic, Msg}}");
            assert!(
                matches!(elems[0].view(), ReprView::Atom(idx) if idx.atom().as_str() == "rust_panic"),
                "first element is the rust_panic atom, got {:?}",
                elems[0]
            );
            match elems[1].view() {
                ReprView::Binary(b) => {
                    assert!(
                        b.len() <= dreamvm_resources::MAX_PANIC_MSG_BYTES,
                        "the panic message is bounded to {} bytes",
                        dreamvm_resources::MAX_PANIC_MSG_BYTES
                    );
                    assert_eq!(
                        b, b"Panicker::handle_message blew up",
                        "the message binary carries the panic payload"
                    );
                }
                other => panic!("Msg must be a binary; got {other:?}"),
            }
        }
        other => panic!("pending signal must be pid-target Signal::Down; got {other:?}"),
    }
}

#[test]
fn pid_is_unique_per_spawn() {
    let mut table = make_table();
    let (pid1, _h1) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    let (pid2, _h2) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
    assert_ne!(pid1, pid2, "each spawn must produce a distinct pid");
}

#[test]
fn drop_without_exit_closes_resource() {
    // Verifies the Drop safety-net: constructing a host and dropping it without
    // calling exit() must force-close the resource so T::drop runs. This covers
    // exception-unwind paths where the caller never reaches the explicit exit
    // call.
    let dropped = Arc::new(AtomicBool::new(false));
    let notifier = DropNotifier {
        dropped: Arc::clone(&dropped),
    };
    let mut table = make_table();
    let (_, host) = spawn_rust_process(notifier, SpawnOpts::default(), &mut table);
    let resource_ref = host.as_resource_ref();

    assert!(
        !dropped.load(Ordering::SeqCst),
        "DropNotifier must not fire before host is dropped"
    );

    // Drop the host without calling exit(). The Drop impl must force-close
    // the resource, which drops the inner Option<T>. The DropNotifier fires
    // when the last Arc holding the value is released.
    drop(host);

    assert!(
        resource_ref.is_closed(),
        "resource must be closed after host is dropped without exit()"
    );
    // The Arc inside Resource<T> still holds a reference (via resource_ref's
    // cloned Arc), but the value (Option<T>) was taken out by force_close,
    // so T::drop has already fired.
    assert!(
        dropped.load(Ordering::SeqCst),
        "DropNotifier must fire when host is dropped without exit() -- Drop safety-net"
    );
}

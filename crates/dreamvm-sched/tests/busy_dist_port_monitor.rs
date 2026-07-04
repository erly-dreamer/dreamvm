//! Live wiring for the `busy_dist_port` system_monitor trigger (busy_port
//! chunks 4-5, the distribution-send leg).
//!
//! The distribution-send analogue of the local-port `busy_port` drain: a local
//! process that drives a peer's outbound distribution queue over `+zdbbl`
//! (recorded on the dist side by
//! `dreamvm_distribution::PeerConnection::take_busy_dist_suspends`, routed to
//! the scheduler as a [`DistEvent::BusyDistPort`]) gets a
//! `{monitor, SusPid, busy_dist_port, DistPort}` delivered to the
//! `system_monitor` process -- but only when the monitor has the
//! `busy_dist_port` flag set.
//!
//! OTP: `erts/emulator/beam/dist.c:3746` (`monitor_busy_dist_port(ctx->c_p,
//! cid)` on the busy up-crossing, gated on
//! `erts_system_monitor_busy_dist_port_cnt`) ->
//! `erl_trace.c:1942-1948` (`monitor_generic(p, am_busy_dist_port, spec)` ->
//! `TUPLE4(am_monitor, p->common.id, am_busy_dist_port, cid)`).
//!
//! These tests drive the scheduler's `apply_dist_events` directly (not through a
//! real 2-node link, which is headless-hard) so the queue/watermark/suspend
//! model at the dist chokepoint -- proven in
//! `dreamvm_distribution::dist_out_queue`'s unit tests -- meets the scheduler's
//! monitor-delivery leg deterministically. Together they cover the full path:
//! oversized send -> busy edge -> recorded suspend -> `BusyDistPort` event ->
//! OTP-shaped monitor message.

use std::sync::Mutex;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets};
use dreamvm_process::SpawnOpts;
use dreamvm_resources::DistEvent;
use dreamvm_sched::{EntryPoint, Scheduler};
use dreamvm_term::{Pid as DreamPid, Port as DreamPort, ReprView, Term};
use erly_symbols::{Atom, Pid as ErlPid, Port as ErlPort};

// Both tests drive the process-global `SYSTEM_MONITOR` static in
// `dreamvm-bif-erlang` (`set_system_monitor` / `get_system_monitor_snapshot`).
// Run in parallel (Rust's default), one test's `system_monitor` fixture can
// overwrite the other's between the arm and the `apply_dist_events` read,
// making the delivery assertion flaky. Serialise them on a per-binary mutex so
// each test holds the global exclusively for its duration -- the deterministic
// fix (mirrors `system_monitor_hooks.rs`); the busy trigger is the queue-size
// crossing modelled by `DistEvent::BusyDistPort`, never a sleep or a race.
static TEST_LOCK: Mutex<()> = Mutex::new(());

fn make_scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new())
}

/// A trivial one-instruction module (`return`). Spawned to seat a pid in the
/// `ProcessTable` as the `system_monitor` target; never run, so its mailbox is
/// inspected exactly as `apply_dist_events` left it.
fn noop_module(atom_table: &AtomTable) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atom_table.intern("busy_dist_mon").expect("intern");
    let func_name = atom_table.intern("run").expect("intern");
    let instructions = vec![Instruction::Label { n: 1 }, Instruction::Return];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        mod_name,
        vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

/// Spawn a monitor process and register it as the `system_monitor` with the
/// `busy_dist_port` flag. Returns its pid.
fn spawn_and_arm_monitor(sched: &mut Scheduler, flag: &str) -> ErlPid {
    let (module, func_idx) = noop_module(sched.atom_table());
    let mon_pid = sched.spawn(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // system_monitor(MonPid, [<flag>])
    let flag_idx = sched.atom_table().intern(flag).expect("intern flag");
    let opts = Term::cons(Term::atom_indexed(flag_idx), Term::nil());
    let canon = dreamvm_bif_erlang::trace::canonicalize_system_monitor_opts(&opts)
        .expect("flag list must canonicalize");
    dreamvm_bif_erlang::trace::set_system_monitor(Some(mon_pid.clone()), canon);
    mon_pid
}

fn sus_pid() -> ErlPid {
    let node = "a@host".parse::<Atom>().unwrap();
    ErlPid::new(node, 42, 0, 0)
}

fn dist_port() -> DreamPort {
    let node = "a@host".parse::<Atom>().unwrap();
    DreamPort::new(ErlPort::new(node, 7, 0))
}

/// With `busy_dist_port` armed, a `BusyDistPort` event delivers
/// `{monitor, SusPid, busy_dist_port, DistPort}` (TUPLE4) into the monitor's
/// mailbox.
#[test]
fn busy_dist_port_event_delivers_otp_shaped_monitor_message() {
    // Recover from a poisoned lock (a sibling test panicked mid-arm): the shared
    // `SYSTEM_MONITOR` is overwritten before it is read, so the poisoning is
    // benign here.
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut sched = make_scheduler();
    let mon_pid = spawn_and_arm_monitor(&mut sched, "busy_dist_port");
    let sender = sus_pid();

    sched.apply_dist_events(vec![DistEvent::BusyDistPort {
        sus_pid: DreamPid::new(sender.clone()),
        dist_port: dist_port(),
    }]);

    let proc = sched
        .process_table()
        .get(&mon_pid)
        .expect("monitor process present");
    assert_eq!(
        proc.inbox.message_len(),
        1,
        "an armed busy_dist_port monitor must receive exactly one message"
    );
    let msg = proc
        .inbox
        .peek_all()
        .into_iter()
        .next()
        .expect("one message");

    // `{monitor, SusPid, busy_dist_port, DistPort}` -- OTP TUPLE4.
    let ReprView::Tuple(elems) = msg.view() else {
        panic!("busy_dist_port monitor message must be a tuple, got {msg:?}");
    };
    assert_eq!(
        elems.len(),
        4,
        "TUPLE4 {{monitor, Pid, busy_dist_port, Port}}"
    );
    assert!(
        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "monitor"),
        "element 0 must be the atom `monitor`"
    );
    assert!(
        matches!(elems[1].view(), ReprView::Pid(p) if *p.inner() == sender),
        "element 1 must be the suspended sender pid"
    );
    assert!(
        matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "busy_dist_port"),
        "element 2 must be the atom `busy_dist_port`"
    );
    assert!(
        matches!(elems[3].view(), ReprView::Port(_)),
        "element 3 must be the distribution controller port"
    );

    dreamvm_bif_erlang::trace::set_system_monitor(None, Term::nil());
}

/// Without the `busy_dist_port` flag (only `busy_port` armed, or no monitor),
/// a `BusyDistPort` event is discarded -- OTP's
/// `erts_system_monitor_busy_dist_port_cnt` guard.
#[test]
fn busy_dist_port_without_flag_is_discarded() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut sched = make_scheduler();
    // Arm only `busy_port` (the local-port flag), NOT `busy_dist_port`.
    let mon_pid = spawn_and_arm_monitor(&mut sched, "busy_port");
    let sender = sus_pid();

    sched.apply_dist_events(vec![DistEvent::BusyDistPort {
        sus_pid: DreamPid::new(sender),
        dist_port: dist_port(),
    }]);

    let proc = sched
        .process_table()
        .get(&mon_pid)
        .expect("monitor process present");
    assert_eq!(
        proc.inbox.message_len(),
        0,
        "a busy_dist_port event must be discarded when only busy_port is armed"
    );

    dreamvm_bif_erlang::trace::set_system_monitor(None, Term::nil());
}

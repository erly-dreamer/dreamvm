//! Live wiring for TRUE `busy_dist_port` process-suspend / resume (#157).
//!
//! The behavioral half of `busy_dist_port` back-pressure that the
//! `busy_dist_port_monitor` tests do NOT cover: where those prove the
//! `system_monitor` observability hook (`BusyDistPort` -> `{monitor, SusPid,
//! busy_dist_port, DistPort}`), these prove that a sender which drove a peer's
//! outbound queue over `+zdbbl` -- under the ACCUMULATING producer, where the
//! queue STAYS busy across sends -- is TRULY suspended off the run queue
//! (`DistEvent::SuspendDistSender` -> `ProcessTable::suspend_on_dist_port`), and
//! that every sender parked on a port resumes at once when it drains
//! (`DistEvent::ResumeDistSenders` -> `ProcessTable::resume_dist_port`).
//!
//! These drive the scheduler's `apply_dist_events` directly (a real 2-node
//! slow-peer link is headless-hard and timing-fragile); the accumulating
//! queue/watermark model that PRODUCES these events is proven deterministically
//! in `dreamvm_distribution::dist_out_queue`'s `accumulating_*` unit tests, and
//! the node-drain leg (`DreamNode::drain_busy_dist_suspends` /
//! `drain_busy_dist_resumes`) is proven in `dreamvm-node`. Together they cover
//! the full path: accumulating send -> busy edge that stays busy -> recorded
//! park -> `SuspendDistSender` -> real process suspend; slow peer drains ->
//! recorded resume -> `ResumeDistSenders` -> real process resume.
//!
//! OTP: `erts/emulator/beam/dist.c:3746` (`erts_suspend` of the sender on the
//! busy up-crossing) and `:4718-4720` (`erts_resume_processes(
//! get_suspended_on_de(dep))` on the down-crossing below `+zdbbl / 2`).

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_resources::DistEvent;
use dreamvm_sched::{EntryPoint, Scheduler};
use dreamvm_term::{Pid as DreamPid, Port as DreamPort};
use erly_symbols::{Atom, Pid as ErlPid, Port as ErlPort};

fn make_scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new())
}

/// A trivial one-instruction module (`return`). Spawned so the sender pid is a
/// resident, schedulable process the suspend can actually hold off the queue --
/// never run, so its status is inspected exactly as `apply_dist_events` left it.
fn noop_module(atom_table: &AtomTable) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atom_table.intern("busy_dist_sus").expect("intern");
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

/// Spawn a resident, schedulable process and return its (erly) pid.
fn spawn_sender(sched: &mut Scheduler) -> ErlPid {
    let (module, func_idx) = noop_module(sched.atom_table());
    sched.spawn(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

fn dist_port(id: u64) -> DreamPort {
    let node = "peer@host".parse::<Atom>().unwrap();
    DreamPort::new(ErlPort::new(node, id, 0))
}

fn status(sched: &Scheduler, pid: &ErlPid) -> ProcessStatus {
    sched
        .process_table()
        .get(pid)
        .expect("process resident")
        .status
        .clone()
}

/// A `SuspendDistSender` event TRULY suspends the sending process (holds it off
/// the run queue); a matching `ResumeDistSenders` on the down-crossing returns
/// it to `Runnable` and queues the wakeup.
#[test]
fn suspend_dist_sender_parks_then_resume_releases() {
    let mut sched = make_scheduler();
    let sender = spawn_sender(&mut sched);
    let port = dist_port(7);

    // Freshly spawned: schedulable.
    assert_ne!(status(&sched, &sender), ProcessStatus::Suspended);

    // Busy up-crossing that stayed busy: park the sender.
    sched.apply_dist_events(vec![DistEvent::SuspendDistSender {
        sus_pid: DreamPid::new(sender.clone()),
        dist_port: port.clone(),
    }]);
    assert_eq!(
        status(&sched, &sender),
        ProcessStatus::Suspended,
        "a SuspendDistSender must hold the sender off the run queue"
    );

    // Down-crossing below +zdbbl/2: resume.
    sched.apply_dist_events(vec![DistEvent::ResumeDistSenders {
        dist_port: port.clone(),
    }]);
    assert_eq!(
        status(&sched, &sender),
        ProcessStatus::Runnable,
        "a ResumeDistSenders must return the parked sender to the run queue"
    );
    assert!(
        sched.process_table().pending_wakeups.contains(&sender),
        "the resumed sender must be queued for re-enqueue (pending_wakeups)"
    );
}

/// The port-keyed resume-all: two senders parked on the SAME busy port both
/// resume on a single down-crossing.
#[test]
fn resume_dist_senders_wakes_all_parked_on_the_port() {
    let mut sched = make_scheduler();
    let a = spawn_sender(&mut sched);
    let b = spawn_sender(&mut sched);
    let port = dist_port(9);

    sched.apply_dist_events(vec![
        DistEvent::SuspendDistSender {
            sus_pid: DreamPid::new(a.clone()),
            dist_port: port.clone(),
        },
        DistEvent::SuspendDistSender {
            sus_pid: DreamPid::new(b.clone()),
            dist_port: port.clone(),
        },
    ]);
    assert_eq!(status(&sched, &a), ProcessStatus::Suspended);
    assert_eq!(status(&sched, &b), ProcessStatus::Suspended);

    sched.apply_dist_events(vec![DistEvent::ResumeDistSenders {
        dist_port: port.clone(),
    }]);
    assert_eq!(status(&sched, &a), ProcessStatus::Runnable);
    assert_eq!(status(&sched, &b), ProcessStatus::Runnable);
}

/// A resume for a DIFFERENT port does not release a sender parked on a still-busy
/// port -- the fast-path/isolation guard: only the drained peer's senders wake.
#[test]
fn resume_of_another_port_leaves_the_sender_parked() {
    let mut sched = make_scheduler();
    let sender = spawn_sender(&mut sched);
    let busy = dist_port(1);
    let other = dist_port(2);

    sched.apply_dist_events(vec![DistEvent::SuspendDistSender {
        sus_pid: DreamPid::new(sender.clone()),
        dist_port: busy.clone(),
    }]);
    sched.apply_dist_events(vec![DistEvent::ResumeDistSenders { dist_port: other }]);
    assert_eq!(
        status(&sched, &sender),
        ProcessStatus::Suspended,
        "an unrelated peer draining must not resume this sender"
    );
}

/// FAST PATH: a scheduler that never sees a `SuspendDistSender` leaves the sender
/// fully schedulable -- no suspend, no latency added to the fast-peer send path.
#[test]
fn no_suspend_event_leaves_the_sender_schedulable() {
    let mut sched = make_scheduler();
    let sender = spawn_sender(&mut sched);
    // A stray resume for a port with nothing parked is a harmless no-op.
    sched.apply_dist_events(vec![DistEvent::ResumeDistSenders {
        dist_port: dist_port(5),
    }]);
    assert_ne!(
        status(&sched, &sender),
        ProcessStatus::Suspended,
        "a fast peer never parks the sender"
    );
}

/// `async_dist` MECHANISM: a sender with `process_flag(async_dist, true)` is NOT
/// suspended by a busy-dist-port up-crossing -- OTP's `ctx->ignore_busy` opt-out
/// (`dist.c:3273`) skips the suspend at `dist.c:3685`, so the send buffers
/// without ever parking the caller. The paired non-`async_dist` sender, driven by
/// the SAME event, IS parked -- proving the flag is what makes the difference.
///
/// This is the tractable half of `async_dist`: driving `apply_dist_events`
/// directly proves the flag gates the suspend at
/// `ProcessTable::suspend_on_dist_port`. A full hermetic differential would need
/// a genuinely saturated 2-node link (a slow real peer holding the outbound queue
/// over `+zdbbl` while a fast sender floods it), which is headless-hard and
/// timing-fragile -- the same reason the base `SuspendDistSender` behavior is
/// proven here rather than over a live link.
#[test]
fn async_dist_sender_is_not_suspended_by_busy_dist_port() {
    let mut sched = make_scheduler();
    let async_sender = spawn_sender(&mut sched);
    let plain_sender = spawn_sender(&mut sched);
    let port = dist_port(11);

    // Opt `async_sender` out of busy back-pressure.
    sched
        .process_table_mut()
        .get_mut(&async_sender)
        .expect("async sender resident")
        .flags
        .async_dist = true;

    // Same busy up-crossing drives BOTH senders' park.
    sched.apply_dist_events(vec![
        DistEvent::SuspendDistSender {
            sus_pid: DreamPid::new(async_sender.clone()),
            dist_port: port.clone(),
        },
        DistEvent::SuspendDistSender {
            sus_pid: DreamPid::new(plain_sender.clone()),
            dist_port: port.clone(),
        },
    ]);

    assert_ne!(
        status(&sched, &async_sender),
        ProcessStatus::Suspended,
        "an async_dist sender must never be parked on a busy dist port"
    );
    assert_eq!(
        status(&sched, &plain_sender),
        ProcessStatus::Suspended,
        "the paired plain sender IS parked -- the flag is the only difference"
    );

    // A down-crossing resume must not disturb the async sender (it was never
    // added to the port's suspend set), and it releases the plain one.
    sched.apply_dist_events(vec![DistEvent::ResumeDistSenders {
        dist_port: port.clone(),
    }]);
    assert_ne!(status(&sched, &async_sender), ProcessStatus::Suspended);
    assert_eq!(status(&sched, &plain_sender), ProcessStatus::Runnable);
}

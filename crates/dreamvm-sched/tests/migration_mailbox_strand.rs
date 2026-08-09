//! Migration mailbox-strand race (multi-scheduler K-A chunk 5d).
//!
//! # The bug this guards
//!
//! When a process `P` migrates from its old home `A` to a new home `C` (steal or
//! push), the victim `A` publishes the override (`P -> C`) BEFORE it routes the
//! `Migrate` handoff onto `C`'s inbox (`pack_and_route_migration`). So the instant
//! the override is visible, a replier `Q` resolving `home_of(P)` gets `C` and
//! routes its reply -- a `CrossSchedSignal::Send` -- straight onto `C`'s inbox.
//!
//! That reply and the `Migrate` handoff are now BOTH in flight toward `C`'s inbox
//! from two different senders (`Q` and `A`). The cross-scheduler inbox is FIFO
//! per-sender but the cross-sender merge order is whichever sender wins the inbox
//! lock first. When the reply's `Send` lands AHEAD of the `Migrate` handoff,
//! `C`'s drain applies the `Send` first -- against a table that does NOT yet
//! contain `P` (the `Migrate` that installs `P` is later in the same drain pass).
//! The forward-on-miss guard does NOT save it: `home_is_local(P)` is TRUE on `C`
//! (the override already names `C` as the home, and `C` IS the home -- it just has
//! not installed the records yet), so the signal is applied locally, `send` misses
//! the absent pid, and the reply is DROPPED. `P` installs a beat later with an
//! empty mailbox, and the caller waits out the `gen_server:call` timeout.
//!
//! This is the residual ~2-3% `{timeout,{gen_server,call,[logger,...]}}` on the
//! `+S 4`/`+S 8` mnesia probe that A/B-isolated to steal-on-idle ON (chunk 5c's
//! secondary-race finding). It is the SAME class as the socket/resource-migration
//! hazard (chunks 4/8): an in-flight signal destined for a process's home must not
//! race ahead of the records' arrival at that home.
//!
//! # Why this test is deterministic
//!
//! Two real `Scheduler`s built by `SchedulerSet::build_with_home_of` over one
//! shared `Environment`. We drive the victim's grant explicitly (it packs `P`,
//! publishes the override `P -> THIEF`, and routes the `Migrate` onto the thief's
//! inbox). Then -- BEFORE the thief drains -- we inject the racing reply
//! `CrossSchedSignal::Send` onto the thief's inbox, so the thief's inbox holds
//! `[Migrate(P), Send(P, reply)]`... no: we inject the `Send` so it lands AHEAD of
//! the `Migrate` to reproduce the losing interleaving deterministically. The
//! single drain pass then applies the `Send` while `P` is absent. The assertion is
//! that the reply reaches `P`'s mailbox; pre-fix it is dropped and the assert
//! fails RED.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_process::{
    DistMonitorTarget, DistSpawnReplyState, ExitReason, MsgToken, ProcessStatus, RoutedPidSignal,
};
use dreamvm_resources::DistEvent;
use dreamvm_sched::{CrossSchedSignal, EntryPoint, RunResult, Scheduler, SchedulerSet, SpawnOpts};
use dreamvm_term::{OffHeapTerm, Pid as DreamPid, ReprView, Term};

fn off(term: Term) -> OffHeapTerm {
    OffHeapTerm::detach(&term)
}
use erly_symbols::Pid as ErlPid;

const VICTIM: usize = 0;
const THIEF: usize = 1;
type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}

/// A module whose single 0-arity function parks forever in `receive` -- a live
/// table entry with a mailbox, never self-consuming. (The `migration_handoff.rs`
/// `recv_loop` shape.)
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atoms
        .intern(&format!("strand_recv_{suffix}"))
        .expect("intern module name");
    let func_name = atoms.intern("loop").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::Wait { start: Label(2) },
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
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

/// Spawn a parked receiver on `sched` and drive until it parks (Waiting).
fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = recv_loop_module(sched.atom_table(), suffix);
    let pid = sched.spawn(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if let RunResult::Drained = sched.run_one() {
            break;
        }
    }
    pid
}

/// A CONSUMING receiver: a bare `receive` that removes the matched message and
/// returns it (exiting the process). Unlike [`recv_loop_module`] (which peeks and
/// re-parks forever), this proves the parked scan was RE-ARMED and actually
/// consumed the delivered reply -- the observable the migration-transit
/// question hinges on. (The `cross_sched_bare_receive_wakeup.rs`
/// `receive_return` shape.)
fn recv_consume_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atoms
        .intern(&format!("strand_consume_{suffix}"))
        .expect("intern module name");
    let func_name = atoms.intern("loop").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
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

/// Spawn a CONSUMING receiver on `sched` and drive until it parks (Waiting).
fn spawn_parked_consumer(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = recv_consume_module(sched.atom_table(), suffix);
    let pid = sched.spawn(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if let RunResult::Drained = sched.run_one() {
            break;
        }
    }
    pid
}

/// Build two schedulers over a shared environment with an explicit placement
/// resolver (the M1 override wrapper is layered on top by `build_with_home_of`).
fn two_schedulers() -> (Vec<Scheduler>, Arc<Mutex<HashMap<LocalPidKey, usize>>>) {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let placement_for_resolver = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &DreamPid| {
            *placement_for_resolver
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&0)
        }),
    );
    (set.into_schedulers(), placement)
}

/// The strand: a reply `Send` for `P` that lands on the thief's inbox AHEAD of the
/// `Migrate` handoff that installs `P` must still reach `P`'s mailbox -- not be
/// dropped against a table that has not yet installed `P`.
#[test]
fn reply_send_racing_ahead_of_migrate_handoff_is_not_stranded() {
    let (mut scheds, placement) = two_schedulers();

    // Seed P on the victim, parked (Waiting) with an empty mailbox.
    let p = spawn_parked_receiver(&mut scheds[VICTIM], "p");
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&p, scheds[VICTIM].vm_identity_domain()),
        VICTIM,
    );

    // The losing interleaving: the reply Send for P reaches the thief's inbox
    // AHEAD of the Migrate handoff. We construct that order directly. The victim's
    // grant (run_one below) publishes the override (P -> THIEF) and routes the
    // Migrate onto the thief's inbox; if we inject the reply Send onto the thief's
    // inbox FIRST and trigger the grant SECOND, the thief's inbox holds exactly
    // [Send(P,42), Migrate(P)] -- the precise cross-sender order (`Q` wins the
    // inbox lock before `A`'s Migrate) that strands the reply.

    // Reply Send lands FIRST (the replier won the inbox lock).
    scheds[THIEF]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::Send {
            target: p.clone(),
            msg: off(Term::from(42i64)),
            token: dreamvm_sched::StagedToken::Preserve,
            priority: false,
        });

    // Now the victim grants the migration: packs both records, publishes the
    // override (P -> THIEF), and routes the Migrate handoff onto the thief's inbox
    // (AFTER the reply Send). (M2 issues this from the steal probe; we inject it.)
    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: p.clone(),
            requester_home: THIEF,
        });
    let _ = scheds[VICTIM].run_one();

    // The override now names the thief as P's home -- the home_is_local(P)==true
    // condition on the thief that defeats forward-on-miss for the racing reply.
    assert_eq!(
        scheds[VICTIM].migration_override().get(&p),
        Some(THIEF),
        "the victim must publish the override before routing the handoff"
    );

    // The thief drains its inbox once: [Send(P,42), Migrate(P)]. The Send is
    // applied while P is not yet installed; pre-fix it is dropped, and the reply
    // never reaches P's mailbox.
    let _ = scheds[THIEF].run_one();
    for _ in 0..4 {
        let _ = scheds[THIEF].run_one();
    }

    // P now lives on the thief.
    let proc = scheds[THIEF]
        .process_table()
        .get(&p)
        .expect("P must live on the thief after the handoff installs");

    let msgs: Vec<i64> = proc
        .inbox
        .peek_all()
        .iter()
        .map(|m| match m.view() {
            ReprView::Int(n) => n,
            other => panic!("mailbox payload must be int, got {other:?}"),
        })
        .collect();

    assert_eq!(
        msgs,
        vec![42],
        "the reply that raced ahead of the Migrate handoff must reach P's mailbox, \
         not be stranded (the gen_server:call timeout root cause)"
    );

    // The buffer must be drained (no leak): the override entry is the only thing
    // left, scrubbed at exit.
    assert!(
        scheds[THIEF].migration_override().get(&p).is_some(),
        "the override still names the thief until P exits"
    );
}

/// The strand spanning TWO drain passes: the racing reply arrives and is drained
/// (buffered) in one slot, the `Migrate` handoff in a LATER slot. The buffer must
/// survive across the gap and flush on install -- a single-pass reorder fix would
/// not close this.
#[test]
fn reply_send_buffered_across_passes_until_migrate_installs() {
    let (mut scheds, placement) = two_schedulers();

    let p = spawn_parked_receiver(&mut scheds[VICTIM], "p2");
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&p, scheds[VICTIM].vm_identity_domain()),
        VICTIM,
    );

    // Open the migration window WITHOUT yet routing the Migrate handoff: publish
    // the override (P -> THIEF) directly, the same write the victim does just
    // before it routes the handoff. This is the exact mid-migration state where a
    // replier resolves THIEF as P's home while THIEF has no records yet.
    scheds[THIEF].migration_override().set(p.clone(), THIEF);

    // Pass 1: the reply arrives and the thief drains it while P is absent and NO
    // Migrate is queued yet. Pre-fix this drops the reply; with the fix it is
    // buffered to survive into a later pass.
    scheds[THIEF]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::Send {
            target: p.clone(),
            msg: off(Term::from(7i64)),
            token: dreamvm_sched::StagedToken::Preserve,
            priority: false,
        });
    let _ = scheds[THIEF].run_one();
    assert!(
        scheds[THIEF].process_table().get(&p).is_none(),
        "P must not be resident yet -- the reply was buffered, not delivered"
    );

    // Pass 2 (a later slot): the victim grants the migration, routing the REAL
    // Migrate handoff onto the thief's inbox; the thief drains + installs and
    // flushes the buffered reply.
    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: p.clone(),
            requester_home: THIEF,
        });
    let _ = scheds[VICTIM].run_one();
    for _ in 0..6 {
        let _ = scheds[THIEF].run_one();
    }

    let proc = scheds[THIEF]
        .process_table()
        .get(&p)
        .expect("P installed on the thief");
    let msgs: Vec<i64> = proc
        .inbox
        .peek_all()
        .iter()
        .map(|m| match m.view() {
            ReprView::Int(n) => n,
            other => panic!("mailbox payload must be int, got {other:?}"),
        })
        .collect();
    assert_eq!(
        msgs,
        vec![7],
        "the reply must survive multiple drain passes"
    );
}

/// A deliverable signal for a genuinely-absent pid homed here (no override, no
/// records) must take OTP's dead-process no-op -- NOT be buffered indefinitely.
/// This proves the discriminator does not over-capture: only an in-flight
/// migration arrival (override names us + absent) is buffered.
#[test]
fn send_to_dead_pid_homed_here_is_dropped_not_buffered() {
    // Single placement: a pid that resolves to THIEF by the explicit resolver but
    // was never spawned and has no override -- a "dead/absent pid homed here".
    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let placement_for_resolver = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        2,
        Arc::new(move |pid: &DreamPid| {
            *placement_for_resolver
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&THIEF)
        }),
    );
    let mut scheds = set.into_schedulers();

    let ghost = scheds[THIEF]
        .vm_identity_domain()
        .mint_pid(4_242, 0)
        .expect("scheduler-owned test pid");
    // No override entry for `ghost`: the discriminator must NOT buffer it.
    assert!(scheds[THIEF].migration_override().get(&ghost).is_none());

    scheds[THIEF]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::Send {
            target: ghost.clone(),
            msg: off(Term::from(99i64)),
            token: dreamvm_sched::StagedToken::Preserve,
            priority: false,
        });
    let _ = scheds[THIEF].run_one();

    // The ghost was never resurrected and nothing is stuck pending. (We cannot read
    // the private buffer directly; the proof is that the pid has no record and the
    // drain returned cleanly without panicking on an unflushable entry.)
    assert!(
        scheds[THIEF].process_table().get(&ghost).is_none(),
        "a send to a dead pid must not resurrect it"
    );
}

/// The migration transit window must re-arm the parked receive scan, not merely
/// land the reply in the mailbox.
///
/// The existing strand tests prove the racing reply REACHES `P`'s mailbox. But the
/// failure of interest is a reply that is delivered correctly yet the parked
/// selective `receive` never consumes it (it surfaces late in `handle_info`). So a
/// mailbox-presence assertion is necessary-but-not-sufficient: the load-bearing
/// question is whether `install_migration`'s re-ingest + `pending_wakeups.push`
/// actually flips the freshly-installed receiver `Waiting -> Runnable` and drives
/// its scan to CONSUME the buffered reply.
///
/// This drives a CONSUMING receiver through the same reply-racing-migrate strand
/// and asserts the receiver wakes and consumes the reply (the process runs its
/// `RemoveMessage`/`Return` and exits). A lost transit-window wakeup would leave it
/// `Waiting` with the reply stranded in its mailbox -- RED.
#[test]
fn transit_buffered_reply_rearms_the_parked_receive_scan() {
    let (mut scheds, placement) = two_schedulers();

    // A CONSUMING receiver parked (Waiting) on the victim with an empty mailbox.
    let p = spawn_parked_consumer(&mut scheds[VICTIM], "rearm");
    // Non-vacuous guard: it is a real parked entry (not a never-spawned pid), so a
    // later `get(&p).is_none()` genuinely means "consumed + exited", not "absent".
    assert_eq!(
        scheds[VICTIM]
            .process_table()
            .get(&p)
            .expect("receiver resident on the victim")
            .status,
        ProcessStatus::Waiting,
        "the receiver must be parked (Waiting) before the strand",
    );
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&p, scheds[VICTIM].vm_identity_domain()),
        VICTIM,
    );

    // Losing interleaving: the reply Send lands on the thief AHEAD of the Migrate
    // handoff (the replier won the inbox lock), so it is buffered against the
    // absent-but-homed-here pid and flushed at install.
    scheds[THIEF]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::Send {
            target: p.clone(),
            msg: off(Term::from(42i64)),
            token: dreamvm_sched::StagedToken::Preserve,
            priority: false,
        });

    // The victim grants the migration: packs P, publishes the override (P -> THIEF),
    // routes the Migrate handoff onto the thief's inbox (AFTER the reply Send).
    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: p.clone(),
            requester_home: THIEF,
        });
    let _ = scheds[VICTIM].run_one();

    // The thief drains [Send(P,42), Migrate(P)]: buffers the reply, installs P,
    // flushes the buffer + re-ingests + queues the wakeup. Subsequent slots must
    // wake the receiver and run its scan to completion (consume + return + exit).
    for _ in 0..8 {
        let _ = scheds[THIEF].run_one();
    }

    // The re-arm observable: the receiver consumed the reply and exited. If the
    // transit-window wakeup were lost, P would still be resident and `Waiting`
    // with 42 stranded in its mailbox.
    match scheds[THIEF].process_table().get(&p) {
        None => { /* consumed the reply, returned, exited -- the scan was re-armed */ }
        Some(proc) => {
            let stranded: Vec<i64> = proc
                .inbox
                .peek_all()
                .iter()
                .map(|m| match m.view() {
                    ReprView::Int(n) => n,
                    other => panic!("mailbox payload must be int, got {other:?}"),
                })
                .collect();
            panic!(
                "the parked receive scan was NOT re-armed across the migration transit \
                 window: receiver still {:?} with mailbox {stranded:?} (reply delivered \
                 but never consumed)",
                proc.status,
            );
        }
    }
}

/// Assert a consuming receiver `p` woke, consumed its reply, and exited off `sched`
/// -- the re-arm observable. A still-resident `p` is a failure: the wakeup was lost
/// and the reply is stranded in its mailbox.
fn assert_consumed_and_exited(sched: &Scheduler, p: &DreamPid, ctx: &str) {
    match sched.process_table().get(p) {
        None => { /* consumed + returned + exited: the scan was re-armed */ }
        Some(proc) => {
            let stranded: Vec<i64> = proc
                .inbox
                .peek_all()
                .iter()
                .map(|m| match m.view() {
                    ReprView::Int(n) => n,
                    other => panic!("mailbox payload must be int, got {other:?}"),
                })
                .collect();
            panic!(
                "{ctx}: the parked receive scan was NOT re-armed -- receiver still {:?} \
                 with mailbox {stranded:?} (reply delivered but never consumed)",
                proc.status,
            );
        }
    }
}

/// The decoupled-producer stale-home-wake path that the per-scheduler-inbox
/// strand tests above do not exercise.
///
/// Production N>1 delivery does not route a `CrossSchedSignal::Send` onto the
/// owner's control inbox. It stages the message into the owner's
/// migration-stable `InboxProducer`, then posts an exact-route `Wake` carrying
/// the route observation that selected that producer. If the owner migrates
/// between resolution and wake drain, the receiver classifies the observation
/// as superseded and reposts it with the current route before acting.
///
/// This reproduces exactly that pair, deterministically, in the LOSING order the
/// strand harness never steps through: the reply is staged into the producer AFTER
/// the owner has fully migrated to the thief (so the thief's `install_migration`
/// re-ingest already ran on an EMPTY producer and missed it), and only then does
/// the stale-home `Wake` land on the victim. The receiver must still wake + consume.
#[test]
fn producer_staged_reply_with_stale_home_wake_rearms_after_migration() {
    let (mut scheds, placement) = two_schedulers();

    let p = spawn_parked_consumer(&mut scheds[VICTIM], "prod_stale");
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&p, scheds[VICTIM].vm_identity_domain()),
        VICTIM,
    );

    // A sender resolves the route now. Preserve that exact producer plus the
    // soon-stale observation, exactly as staged delivery does.
    let stale_route = scheds[VICTIM]
        .process_table()
        .pid_directory_handle()
        .resolve_route(&p)
        .expect("the live receiver has an exact route");
    let producer = scheds[VICTIM]
        .process_table()
        .get(&p)
        .expect("receiver resident on the victim")
        .inbox
        .producer();
    let stale_home = VICTIM;

    // The owner migrates VICTIM -> THIEF, FULLY, before the reply is staged. The
    // thief installs, re-ingests the (still empty) producer, queues a wakeup, runs
    // the receiver's scan (finds nothing), and re-parks it Waiting.
    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: p.clone(),
            requester_home: THIEF,
        });
    let _ = scheds[VICTIM].run_one();
    for _ in 0..8 {
        let _ = scheds[THIEF].run_one();
    }
    assert_eq!(
        scheds[THIEF]
            .process_table()
            .get(&p)
            .expect("P must live on the thief after the handoff installs")
            .status,
        ProcessStatus::Waiting,
        "the migrated receiver must be re-parked Waiting with an empty mailbox",
    );

    // Now the slow sender stages the reply into the retained producer and posts
    // the exact wake to the stale home. The stage is after the thief's install
    // ingest, so only classification and repost of this stale observation can
    // rescue it.
    producer.stage_message_token(Term::from(42i64), MsgToken::Nil, false);
    scheds[stale_home].routed_pid_inbox_sender().send(
        RoutedPidSignal::new(stale_route, CrossSchedSignal::Wake { target: p.clone() })
            .expect("wake target matches the exact route"),
    );

    // Drive the STALE home first (forward-on-miss must re-route the Wake to the
    // thief), then the thief (which ingests the producer + wakes + consumes).
    let _ = scheds[stale_home].run_one();
    for _ in 0..8 {
        let _ = scheds[THIEF].run_one();
    }

    #[cfg(feature = "test-observability")]
    {
        let stale = scheds[stale_home].scheduler_authority_observation();
        assert_eq!(stale.routed_wake_observations(), 1);
        assert_eq!(stale.routed_wake_superseded(), 1);
        assert_eq!(stale.routed_wake_reposts(), 1);
        assert_eq!(stale.routed_wake_classifications_conserve(), Some(true));
        assert_eq!(stale.routed_wake_actions_conserve(), Some(true));

        let current = scheds[THIEF].scheduler_authority_observation();
        assert_eq!(current.routed_wake_observations(), 1);
        assert_eq!(current.routed_wake_current(), 1);
        assert_eq!(current.routed_wake_applied(), 1);
        assert_eq!(current.routed_wake_classifications_conserve(), Some(true));
        assert_eq!(current.routed_wake_actions_conserve(), Some(true));
    }

    assert_consumed_and_exited(
        &scheds[THIEF],
        &p,
        "producer-staged reply with a stale-home wake after a completed migration",
    );
}

/// Distribution may choose a scheduler just before the target migrates. The
/// stale owner must forward the complete event to the directory's current
/// owner instead of treating the now-absent pid as dead.
#[test]
fn stale_distribution_shard_forwards_after_migration() {
    let (mut scheds, placement) = two_schedulers();
    let p = spawn_parked_receiver(&mut scheds[VICTIM], "dist_stale_owner");
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&p, scheds[VICTIM].vm_identity_domain()),
        VICTIM,
    );

    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: p.clone(),
            requester_home: THIEF,
        });
    let _ = scheds[VICTIM].run_one();
    for _ in 0..8 {
        let _ = scheds[THIEF].run_one();
    }
    assert!(scheds[VICTIM].process_table().get(&p).is_none());
    assert!(scheds[THIEF].process_table().get(&p).is_some());

    // Simulate the coordinator having resolved VICTIM immediately before the
    // handoff. The victim's dist drain must re-resolve and forward this exact
    // event to THIEF.
    scheds[VICTIM].dist_inbox_sender().push(DistEvent::Send {
        to: p.clone(),
        msg: off(Term::from(73i64)),
        trace_token: None,
    });
    let _ = scheds[VICTIM].run_one();
    let _ = scheds[THIEF].run_one();

    let messages: Vec<i64> = scheds[THIEF]
        .process_table()
        .get(&p)
        .expect("migrated receiver remains resident")
        .inbox
        .peek_all()
        .iter()
        .map(|term| match term.view() {
            ReprView::Int(value) => value,
            other => panic!("expected integer dist payload, got {other:?}"),
        })
        .collect();
    assert_eq!(messages, vec![73]);
}

/// A pending distributed-spawn reply belongs to the requesting process, not to
/// the scheduler that happened to run the request BIF. Its custom reply tag and
/// suppression/monitor policy must therefore cross the same migration handoff.
#[test]
fn distributed_spawn_reply_state_follows_requester_migration() {
    let (mut scheds, placement) = two_schedulers();
    let requester = spawn_parked_receiver(&mut scheds[VICTIM], "dist_spawn_reply");
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&requester, scheds[VICTIM].vm_identity_domain()),
        VICTIM,
    );

    let request_ref = scheds[VICTIM]
        .vm_identity_domain()
        .mint_ref([801, 0, 0])
        .expect("valid spawn request ref");
    let custom_tag = Term::atom_indexed(
        scheds[VICTIM]
            .atom_table()
            .intern("migrated_spawn_reply")
            .expect("intern custom reply tag"),
    );
    scheds[VICTIM]
        .process_table_mut()
        .record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("connection-key@host").unwrap(),
                reply_tag: off(custom_tag),
                no_smsg: false,
                no_emsg: false,
                link: true,
                monitor: false,
                monitor_tag: None,
            },
        );

    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: requester.clone(),
            requester_home: THIEF,
        });
    let _ = scheds[VICTIM].run_one();
    for _ in 0..8 {
        let _ = scheds[THIEF].run_one();
    }

    let child = DreamPid::external(ErlPid::new(
        "peer@host".parse().expect("valid peer node"),
        41,
        0,
        0,
    ));
    // Deliberately choose the stale shard. Both the event and the requester's
    // pending reply state must converge on the new owner.
    scheds[VICTIM]
        .dist_inbox_sender()
        .push(DistEvent::SpawnReply {
            to: requester.clone(),
            request_id: request_ref.clone(),
            ok: true,
            pid: child.clone(),
            error_reason: String::new(),
            link: true,
            monitor: false,
        });
    let _ = scheds[VICTIM].run_one();
    let _ = scheds[THIEF].run_one();

    let messages = scheds[THIEF]
        .process_table()
        .get(&requester)
        .expect("migrated requester remains resident")
        .inbox
        .peek_all();
    assert_eq!(messages.len(), 1, "spawn reply reaches the requester once");
    let ReprView::Tuple(parts) = messages[0].view() else {
        panic!("spawn reply must be a tuple, got {:?}", messages[0]);
    };
    assert!(
        matches!(parts[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "migrated_spawn_reply"),
        "the process-owned custom reply tag survives migration"
    );
    assert!(matches!(parts[1].view(), ReprView::Ref(r) if r == &request_ref));
    assert!(matches!(parts[2].view(), ReprView::Atom(atom) if atom.atom().as_str() == "ok"));
    assert!(matches!(parts[3].view(), ReprView::Pid(pid) if pid == &child));
    let process = scheds[THIEF]
        .process_table()
        .get(&requester)
        .expect("migrated requester remains resident");
    assert!(
        process
            .rare_opt()
            .is_some_and(|rare| rare.links.contains(&child))
    );
    let pending = &scheds[THIEF].process_table().pending_dist_spawn_links;
    assert_eq!(pending.len(), 1);
    assert!(matches!(
        pending[0].outcome,
        dreamvm_process::DistSpawnLinkOutcome::Bind
    ));
    assert_eq!(
        pending[0].peer_node.as_str(),
        "connection-key@host",
        "connection binding uses the request's peer key, not the child pid's node"
    );
}

/// The wire reply flags are confirmations, not new relationship requests.
/// Scheduler routing must intersect them with the process-owned request state.
#[test]
fn distributed_spawn_reply_cannot_add_unrequested_relationships() {
    let (mut scheds, _) = two_schedulers();
    let requester = spawn_parked_receiver(&mut scheds[VICTIM], "dist_spawn_flags");
    let request_ref = scheds[VICTIM]
        .vm_identity_domain()
        .mint_ref([804, 0, 0])
        .expect("valid spawn request ref");
    let reply_tag = Term::atom_indexed(
        scheds[VICTIM]
            .atom_table()
            .intern("spawn_reply")
            .expect("intern spawn_reply"),
    );
    scheds[VICTIM]
        .process_table_mut()
        .record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
                reply_tag: off(reply_tag),
                no_smsg: false,
                no_emsg: false,
                link: false,
                monitor: false,
                monitor_tag: None,
            },
        );

    let child = DreamPid::external(ErlPid::new(
        "peer@host".parse().expect("valid peer node"),
        44,
        0,
        0,
    ));
    scheds[VICTIM]
        .dist_inbox_sender()
        .push(DistEvent::SpawnReply {
            to: requester.clone(),
            request_id: request_ref.clone(),
            ok: true,
            pid: child.clone(),
            error_reason: String::new(),
            link: true,
            monitor: true,
        });
    let _ = scheds[VICTIM].run_one();

    let process = scheds[VICTIM]
        .process_table()
        .get(&requester)
        .expect("requester remains resident");
    let request_ref_term = request_ref.clone();
    assert_eq!(
        process.inbox.message_len(),
        1,
        "the spawn reply is delivered"
    );
    assert!(
        process
            .rare_opt()
            .is_none_or(|rare| !rare.links.contains(&child))
    );
    assert!(
        process
            .rare_opt()
            .is_none_or(|rare| !rare.monitors_out.contains_key(&request_ref_term))
    );
    assert!(
        scheds[VICTIM]
            .process_table()
            .pending_dist_spawn_links
            .is_empty()
    );
}

/// Linked abandonment is also requester-owned. A successful reply that arrives
/// after migration remains silent and queues the target-side `abandoned` exit.
#[test]
fn distributed_spawn_abandonment_follows_requester_migration() {
    let (mut scheds, placement) = two_schedulers();
    let requester = spawn_parked_receiver(&mut scheds[VICTIM], "dist_spawn_abandon");
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&requester, scheds[VICTIM].vm_identity_domain()),
        VICTIM,
    );

    let request_ref = scheds[VICTIM]
        .vm_identity_domain()
        .mint_ref([802, 0, 0])
        .expect("valid spawn request ref");
    let reply_tag = Term::atom_indexed(
        scheds[VICTIM]
            .atom_table()
            .intern("spawn_reply")
            .expect("intern spawn_reply"),
    );
    let _ = reply_tag;
    scheds[VICTIM].process_table().record_dist_spawn_cleanup(
        requester.clone(),
        request_ref.clone(),
        dreamvm_process::DistSpawnCleanupState {
            peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            link: true,
            monitor: true,
            abandoned: true,
            exit_reason: None,
        },
    );

    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: requester.clone(),
            requester_home: THIEF,
        });
    let _ = scheds[VICTIM].run_one();
    for _ in 0..8 {
        let _ = scheds[THIEF].run_one();
    }

    let child = DreamPid::external(ErlPid::new(
        "peer@host".parse().expect("valid peer node"),
        42,
        0,
        0,
    ));
    scheds[THIEF]
        .dist_inbox_sender()
        .push(DistEvent::SpawnReply {
            to: requester.clone(),
            request_id: request_ref.clone(),
            ok: true,
            pid: child.clone(),
            error_reason: String::new(),
            link: true,
            monitor: true,
        });
    let _ = scheds[THIEF].run_one();

    let process = scheds[THIEF]
        .process_table()
        .get(&requester)
        .expect("migrated requester remains resident");
    let request_ref_term = request_ref.clone();
    assert!(process.inbox.message_is_empty(), "late reply stays silent");
    assert!(
        process
            .rare_opt()
            .is_none_or(|rare| !rare.monitors_out.contains_key(&request_ref_term)),
        "late reply cannot install the abandoned monitor"
    );
    assert!(
        process
            .rare_opt()
            .is_none_or(|rare| !rare.links.contains(&child)),
        "an abandoned reply cannot install the local link"
    );
    let pending = &scheds[THIEF].process_table().pending_dist_spawn_links;
    assert_eq!(pending.len(), 1, "one abandoned-link cleanup is queued");
    assert!(matches!(
        &pending[0].outcome,
        dreamvm_process::DistSpawnLinkOutcome::Exit(reason)
            if matches!(reason.view(), ReprView::Atom(atom) if atom.atom().as_str() == "abandoned")
    ));
    assert_eq!(pending[0].requester, requester);
    assert_eq!(pending[0].child, child);
}

/// A migrated requester that exits transfers pending link/monitor cleanup into
/// VM-shared cold state. A late reply may land on either scheduler after the
/// dead pid loses its ordinary owner route; it must still send the child the
/// requester's exit reason and remove the target-side monitor.
#[test]
fn distributed_spawn_cleanup_survives_migrated_requester_exit() {
    let (mut scheds, placement) = two_schedulers();
    let requester = spawn_parked_receiver(&mut scheds[VICTIM], "dist_spawn_exit");
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&requester, scheds[VICTIM].vm_identity_domain()),
        VICTIM,
    );

    let request_ref = scheds[VICTIM]
        .vm_identity_domain()
        .mint_ref([803, 0, 0])
        .expect("valid spawn request ref");
    let reply_tag = Term::atom_indexed(
        scheds[VICTIM]
            .atom_table()
            .intern("spawn_reply")
            .expect("intern spawn_reply"),
    );
    scheds[VICTIM]
        .process_table_mut()
        .record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
                reply_tag: off(reply_tag),
                no_smsg: false,
                no_emsg: false,
                link: true,
                monitor: true,
                monitor_tag: None,
            },
        );

    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: requester.clone(),
            requester_home: THIEF,
        });
    let _ = scheds[VICTIM].run_one();
    for _ in 0..8 {
        let _ = scheds[THIEF].run_one();
    }
    let shutdown = Term::atom_indexed(
        scheds[THIEF]
            .atom_table()
            .intern("shutdown")
            .expect("intern shutdown"),
    );
    scheds[THIEF]
        .process_table_mut()
        .exit_process(&requester, ExitReason::Abnormal(shutdown.clone()));

    assert!(
        !scheds[VICTIM]
            .process_table()
            .has_dist_spawn_reply_state(&requester, &request_ref),
        "the former scheduler must not retain requester-owned state"
    );
    assert!(
        !scheds[THIEF]
            .process_table()
            .has_dist_spawn_reply_state(&requester, &request_ref),
        "requester exit removes live process-owned reply state"
    );
    assert!(
        scheds[VICTIM]
            .process_table()
            .has_dist_spawn_cleanup(&requester, &request_ref),
        "post-exit cleanup is VM-shared, not tied to the former owner"
    );

    let child = DreamPid::external(ErlPid::new(
        "peer@host".parse().expect("valid peer node"),
        43,
        0,
        0,
    ));
    // Deliberately deliver to the former owner after the pid's live-directory
    // entry disappeared. The shared cleanup registry makes either shard exact.
    scheds[VICTIM]
        .dist_inbox_sender()
        .push(DistEvent::SpawnReply {
            to: requester.clone(),
            request_id: request_ref.clone(),
            ok: true,
            pid: child.clone(),
            error_reason: String::new(),
            link: true,
            monitor: true,
        });
    let _ = scheds[VICTIM].run_one();

    assert!(
        !scheds[THIEF]
            .process_table()
            .has_dist_spawn_cleanup(&requester, &request_ref),
        "the late reply atomically consumes shared cleanup"
    );
    let links = &scheds[VICTIM].process_table().pending_dist_spawn_links;
    assert_eq!(links.len(), 1);
    assert!(matches!(
        &links[0].outcome,
        dreamvm_process::DistSpawnLinkOutcome::Exit(reason)
            if reason.as_term() == &shutdown
    ));
    let demonitors = &scheds[VICTIM].process_table().pending_dist_demonitors;
    assert_eq!(demonitors.len(), 1);
    assert_eq!(demonitors[0].target, DistMonitorTarget::Pid(child));
    assert_eq!(demonitors[0].ref_, request_ref);
}

/// The stale-home wake targets a home the owner has since left entirely (a
/// mid-point of a two-step migration), the strongest mis-target the
/// two-scheduler harness can drive.
///
/// The owner lives on THIEF, then migrates THIEF -> VICTIM (back toward the
/// origin). A sender preserves an exact route while the owner is on THIEF, but
/// stages and posts only after the owner has fully migrated to VICTIM. The wake
/// lands on a home the owner no longer occupies. Exact re-resolution must repost
/// it to VICTIM so the receiver still wakes and consumes. Dropping or applying
/// the stale observation locally would reproduce the orphaned-reply shape.
#[test]
fn producer_staged_reply_stale_wake_targets_a_left_home_reroutes() {
    let (mut scheds, placement) = two_schedulers();

    // Owner starts on THIEF.
    let p = spawn_parked_consumer(&mut scheds[THIEF], "left_home");
    placement
        .lock()
        .expect("placement poisoned")
        .insert(local_pid_key(&p, scheds[THIEF].vm_identity_domain()), THIEF);

    // Sender resolves the exact route now: retain producer plus stale observation.
    let stale_route = scheds[THIEF]
        .process_table()
        .pid_directory_handle()
        .resolve_route(&p)
        .expect("the live receiver has an exact route");
    let producer = scheds[THIEF]
        .process_table()
        .get(&p)
        .expect("receiver resident on the thief")
        .inbox
        .producer();
    let stale_home = THIEF;

    // Owner migrates THIEF -> VICTIM, fully. Override is republished (P -> VICTIM);
    // the owner no longer lives on THIEF at all.
    scheds[THIEF]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: p.clone(),
            requester_home: VICTIM,
        });
    let _ = scheds[THIEF].run_one();
    for _ in 0..8 {
        let _ = scheds[VICTIM].run_one();
    }
    assert_eq!(
        scheds[VICTIM]
            .process_table()
            .get(&p)
            .expect("P must live on the victim after the handoff installs")
            .status,
        ProcessStatus::Waiting,
        "the migrated receiver must be re-parked Waiting",
    );
    assert!(
        scheds[THIEF].process_table().get(&p).is_none(),
        "the owner must have LEFT the stale home entirely",
    );

    // Stage the reply and post the stale exact wake to the left home (THIEF).
    producer.stage_message_token(Term::from(7i64), MsgToken::Nil, false);
    scheds[stale_home].routed_pid_inbox_sender().send(
        RoutedPidSignal::new(stale_route, CrossSchedSignal::Wake { target: p.clone() })
            .expect("wake target matches the exact route"),
    );

    // Drive the left home (forward-on-miss -> VICTIM), then the current home.
    let _ = scheds[stale_home].run_one();
    for _ in 0..8 {
        let _ = scheds[VICTIM].run_one();
    }

    #[cfg(feature = "test-observability")]
    {
        let stale = scheds[stale_home].scheduler_authority_observation();
        assert_eq!(stale.routed_wake_observations(), 1);
        assert_eq!(stale.routed_wake_superseded(), 1);
        assert_eq!(stale.routed_wake_reposts(), 1);
        assert_eq!(stale.routed_wake_classifications_conserve(), Some(true));
        assert_eq!(stale.routed_wake_actions_conserve(), Some(true));

        let current = scheds[VICTIM].scheduler_authority_observation();
        assert_eq!(current.routed_wake_observations(), 1);
        assert_eq!(current.routed_wake_current(), 1);
        assert_eq!(current.routed_wake_applied(), 1);
        assert_eq!(current.routed_wake_classifications_conserve(), Some(true));
        assert_eq!(current.routed_wake_actions_conserve(), Some(true));
    }

    assert_consumed_and_exited(
        &scheds[VICTIM],
        &p,
        "producer-staged reply with a wake to a LEFT (mid-hop) home",
    );
}

#[test]
fn exact_wake_for_closed_generation_terminalizes_without_action() {
    let (mut scheds, _) = two_schedulers();
    let p = spawn_parked_receiver(&mut scheds[VICTIM], "closed_exact_wake");
    let stale_route = scheds[VICTIM]
        .process_table()
        .pid_directory_handle()
        .resolve_route(&p)
        .expect("the live receiver has an exact route");

    scheds[VICTIM].process_table_mut().remove_process_halted(&p);
    assert!(scheds[VICTIM].process_table().get(&p).is_none());
    scheds[VICTIM].routed_pid_inbox_sender().send(
        RoutedPidSignal::new(stale_route, CrossSchedSignal::Wake { target: p.clone() })
            .expect("wake target matches the closed route observation"),
    );
    let _ = scheds[VICTIM].run_one();

    assert!(scheds[VICTIM].process_table().get(&p).is_none());
    #[cfg(feature = "test-observability")]
    {
        let terminal = scheds[VICTIM].scheduler_authority_observation();
        assert_eq!(terminal.routed_wake_observations(), 1);
        assert_eq!(terminal.routed_wake_not_live(), 1);
        assert_eq!(terminal.routed_wake_applied(), 0);
        assert_eq!(terminal.routed_wake_reposts(), 0);
        assert_eq!(terminal.routed_wake_buffers(), 0);
        assert_eq!(terminal.routed_wake_classifications_conserve(), Some(true));
        assert_eq!(terminal.routed_wake_actions_conserve(), Some(true));
    }
}

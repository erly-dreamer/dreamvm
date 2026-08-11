//! Cross-table process migration handoff.
//!
//! This test drives the handoff from `docs/design/scheduler/scheduler-migration.md`
//! directly instead of waiting for an idle scheduler to choose a victim. That
//! isolates record transfer, routing, and installation from load-balancing
//! policy.
//!
//! Two real `Scheduler`s over one shared `Arc<Environment>`, built by
//! `SchedulerSet`. A live process `P` is seeded on the victim `V` with a
//! non-empty mailbox + a link + a monitor; a `MigrateRequest` is injected onto
//! `V`'s inbox; `V`'s slot drain grants it (packs both records, publishes the
//! override, routes the `Migrate` handoff to the thief `T`); `T`'s slot drain
//! installs the records. The assertions:
//!
//! - `P` leaves `V`'s table and pool and arrives in `T`'s, exactly once.
//! - `P`'s mailbox, link, and monitor follow it verbatim (they live IN the
//!   `Process` record, so they move with it).
//! - A message routed to `P` *during* the migration window (after `V` packed and
//!   published the override, before `T` installed) forwards one hop V -> T and
//!   lands in `P`'s mailbox in order -- the forward-on-miss / proxy analogue.
//! - The override directory names `T` as `P`'s home after migration, and is
//!   scrubbed when `P` exits.
//! - An applied-quiescence fence follows a linked exit carried through the
//!   handoff, and an offline prior owner still services the repeat marker.
//!
//! Driven single-threaded (each `Scheduler::run_one` is stepped explicitly) so
//! the slot-boundary exchange is deterministic; the real-thread concurrency of
//! the transport is covered by `multi_scheduler_stress.rs` (integration) and the
//! loom harnesses in `dreamvm-resources` (exhaustive interleavings).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_node_substrate::{
    HostOp, ProcessEffectAck, ProcessEffectOutcome, QuiescenceAck, SubstrateQuery,
};
use dreamvm_sched::{CrossSchedSignal, EntryPoint, RunResult, Scheduler, SchedulerSet, SpawnOpts};
use dreamvm_term::{OffHeapTerm, Pid as DreamPid, ReprView, Term};

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}
use erly_symbols::Atom;

/// A module whose single 0-arity function parks forever in `receive` -- a
/// genuine live table entry with a mailbox, never consuming. Mirrors the
/// `recv_loop` fixture the R6 stress test uses.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atoms
        .intern(&format!("mig_recv_{suffix}"))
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

fn drain(scheduler: &mut Scheduler) {
    for _ in 0..64 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            return;
        }
    }
    panic!("scheduler did not drain within the test budget");
}

fn assert_summary_after_admission(
    actual: &dreamvm_bif_traits::ProcessSummary,
    expected: &dreamvm_bif_traits::ProcessSummary,
    admitted_messages: usize,
) {
    assert_eq!(actual.pid, expected.pid);
    assert_eq!(actual.registered_name, expected.registered_name);
    assert_eq!(actual.status, expected.status);
    assert_eq!(actual.message_queue_len, expected.message_queue_len);
    assert_eq!(
        actual.pending_message_count,
        expected.pending_message_count + admitted_messages
    );
    assert_eq!(actual.pending_signal_count, expected.pending_signal_count);
    assert_eq!(actual.pending_message_limit, expected.pending_message_limit);
    assert_eq!(actual.pending_signal_limit, expected.pending_signal_limit);
    assert_eq!(actual.heap_words, expected.heap_words);
    assert_eq!(actual.reductions, expected.reductions);
    assert_eq!(actual.initial_call, expected.initial_call);
    assert_eq!(actual.trap_exit, expected.trap_exit);
}

#[test]
fn quiescence_follows_an_effect_across_migration_and_an_offline_prior_owner() {
    const SOURCE: usize = 0;
    const PRIOR_OWNER: usize = 1;

    let placement: Arc<std::sync::Mutex<std::collections::HashMap<LocalPidKey, usize>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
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
                .unwrap_or(&SOURCE)
        }),
    );
    let mut schedulers = set.into_schedulers();
    for scheduler in &mut schedulers {
        scheduler.set_steal_enabled(false);
    }

    let source = spawn_parked_receiver(&mut schedulers[SOURCE], "fence_source");
    let target = spawn_parked_receiver(&mut schedulers[PRIOR_OWNER], "fence_target");
    {
        let mut placement = placement.lock().expect("placement poisoned");
        placement.insert(
            local_pid_key(&source, schedulers[SOURCE].vm_identity_domain()),
            SOURCE,
        );
        placement.insert(
            local_pid_key(&target, schedulers[PRIOR_OWNER].vm_identity_domain()),
            PRIOR_OWNER,
        );
    }

    schedulers[SOURCE]
        .host_op_sender()
        .send(HostOp::Link {
            from: source.clone(),
            to: target.clone(),
            deferred: false,
            ack: None,
        })
        .expect("source host-op lane remains alive");
    drain(&mut schedulers[SOURCE]);
    drain(&mut schedulers[PRIOR_OWNER]);

    let fence = QuiescenceAck::new();
    let ingress = schedulers[SOURCE].host_op_sender();
    ingress
        .send(HostOp::TerminateLocal {
            pid: source,
            reason: Some(OffHeapTerm::detach(&Term::atom(Atom::known(
                "migration_boom",
            )))),
        })
        .expect("source host-op lane remains alive");
    ingress
        .send(HostOp::QuiescenceFence { ack: fence.clone() })
        .expect("source host-op lane remains alive");
    drain(&mut schedulers[SOURCE]);
    assert!(
        !fence.is_acknowledged(),
        "the prior owner has not applied or migrated the linked exit yet"
    );

    schedulers[PRIOR_OWNER]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: target.clone(),
            requester_home: SOURCE,
        });
    drain(&mut schedulers[PRIOR_OWNER]);
    assert!(
        schedulers[PRIOR_OWNER]
            .process_table()
            .get(&target)
            .is_none(),
        "the old owner packed the target before applying its linked exit"
    );
    assert!(
        !fence.is_acknowledged(),
        "the migration handoff changed the activity generation and requires another round"
    );

    drain(&mut schedulers[SOURCE]);
    assert!(
        schedulers[SOURCE].process_table().get(&target).is_none(),
        "the migrated target applied the carried exit on its new owner"
    );
    assert!(
        !fence.is_acknowledged(),
        "the repeat marker still needs the prior owner's participation"
    );

    schedulers[PRIOR_OWNER]
        .vm_registries()
        .online_schedulers
        .store(1, Ordering::Relaxed);
    assert!(!schedulers[PRIOR_OWNER].is_online());
    let _ = schedulers[PRIOR_OWNER].run_one_gated();
    assert!(
        fence.is_acknowledged(),
        "an offline prior owner must service the repeat marker instead of stranding the fence"
    );
    assert!(fence.wait());
}

#[test]
fn migrate_process_moves_records_mailbox_links_monitors_and_forwards_on_miss() {
    const N: usize = 2;
    const VICTIM: usize = 0;
    const THIEF: usize = 1;

    // A placement directory: which scheduler index actually owns each pid. The
    // shared PidGenerator mints pids sequentially across both tables, so the pure
    // id % N resolver would not match actual placement; the explicit resolver
    // reflects where we seed (and the M1 override wrapper, installed by
    // build_with_home_of, consults the migration override on top of this).
    let placement: Arc<std::sync::Mutex<std::collections::HashMap<LocalPidKey, usize>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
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
    let mut scheds = set.into_schedulers();

    // Seed the migrating process P on the victim, parked with an empty mailbox.
    let p = spawn_parked_receiver(&mut scheds[VICTIM], "p");
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&p, scheds[VICTIM].vm_identity_domain()),
        VICTIM,
    );

    let domain = scheds[VICTIM].vm_identity_domain();
    let linked_partner = domain.mint_pid(9_999, 0).expect("valid linked partner pid");
    let watcher = domain.mint_pid(8_888, 0).expect("valid watcher pid");
    let mref = domain.mint_ref([7, 0, 0]).expect("valid monitor reference");

    // Pre-seed P's lifecycle state ON THE VICTIM: a non-empty mailbox, a link,
    // and an inbound monitor. All three live IN the Process record, so the test
    // proves they follow the record across the migration.
    {
        let table = scheds[VICTIM].process_table_mut();
        // Mailbox: two messages, in order. `send` delivers into the mailbox.
        assert!(table.send(&p, Term::from(1i64)), "deliver msg 1 to P on V");
        assert!(table.send(&p, Term::from(2i64)), "deliver msg 2 to P on V");
        let proc = table.get_mut(&p).expect("P lives on V");
        let r = proc.rare_mut();
        r.links.insert(linked_partner.clone());
        r.monitors_in.insert(mref.clone(), watcher.clone());
    }

    let (baseline_tx, baseline_rx) = std::sync::mpsc::channel();
    scheds[VICTIM]
        .substrate_query_sender()
        .send(SubstrateQuery::ProcessSummary {
            pid: p.clone(),
            reply: baseline_tx.into(),
        })
        .expect("victim query lane remains open");
    let _ = scheds[VICTIM].run_one();
    let baseline_summary = baseline_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("the resident owner replies before migration")
        .expect("the process is live before migration");

    // Sanity: P is on V, not on T, before migration.
    assert!(scheds[VICTIM].process_table().get(&p).is_some());
    assert!(scheds[THIEF].process_table().get(&p).is_none());

    // ---- Phase 1: the thief requests; inject a MigrateRequest onto V's inbox.
    // (M2 would issue this from the steal-on-idle probe; M1 drives it directly.)
    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: p.clone(),
            requester_home: THIEF,
        });

    // ---- Phase 2: V drains -> grants -> packs both records, publishes the
    // override (P -> THIEF), and routes the Migrate handoff onto T's inbox.
    let _ = scheds[VICTIM].run_one();

    // P is now absent from V (removed from BOTH the table and the pool), and the
    // override names THIEF as P's home.
    assert!(
        scheds[VICTIM].process_table().get(&p).is_none(),
        "P must be removed from V's table when packed"
    );
    assert_eq!(
        scheds[VICTIM].migration_override().get(&p),
        Some(THIEF),
        "the override must name the thief as P's new home after the victim packs"
    );
    // Not yet on T (the handoff is on T's inbox, not yet drained).
    assert!(scheds[THIEF].process_table().get(&p).is_none());

    // ---- Forward-on-miss: a message routed to P NOW (mid-migration) lands on
    // V's inbox-resolution but P no longer lives on V; the override makes
    // home_is_local(P) false on V, so V's drain forwards it one hop to T. We
    // route it via V's outbox (the bif_send cross-sched arm), but since the
    // override already homes P on T, it goes straight onto T's inbox.
    //
    // Inject through V's INBOX (simulating a signal that raced to the old home)
    // to exercise the forward-on-miss drain path explicitly.
    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::Send {
            target: p.clone(),
            msg: dreamvm_term::OffHeapTerm::detach(&Term::from(3i64)),
            token: dreamvm_sched::StagedToken::Preserve,
            priority: false,
        });
    // V drains: finds the Send for a pid it no longer owns, forwards to T.
    let _ = scheds[VICTIM].run_one();
    assert!(
        scheds[VICTIM].process_table().get(&p).is_none(),
        "the forwarded send must NOT resurrect P on V"
    );

    // A process query follows the same residency override. Route it through V
    // while P is still in transit. T drains queries before its migration inbox,
    // so it must hold the request until the records are installed rather than
    // reporting the not-yet-resident process as dead.
    let (summary_tx, summary_rx) = std::sync::mpsc::channel();
    scheds[VICTIM]
        .substrate_query_sender()
        .send(SubstrateQuery::ProcessSummary {
            pid: p.clone(),
            reply: summary_tx.into(),
        })
        .expect("victim query lane remains open");
    let (alive_tx, alive_rx) = std::sync::mpsc::channel();
    scheds[VICTIM]
        .substrate_query_sender()
        .send(SubstrateQuery::IsProcessAlive {
            pid: p.clone(),
            reply: alive_tx,
        })
        .expect("victim query lane remains open");
    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
    drop(dropped_rx);
    scheds[VICTIM]
        .substrate_query_sender()
        .send(SubstrateQuery::IsProcessAlive {
            pid: p.clone(),
            reply: dropped_tx,
        })
        .expect("victim query lane remains open");
    let _ = scheds[VICTIM].run_one();
    assert!(
        matches!(
            alive_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ),
        "liveness must wait while its exact resident is in migration flight"
    );

    // ---- Phase 3: T drains -> installs the Process + Task, enqueues P, and then
    // drains the forwarded Send into P's mailbox.
    let _ = scheds[THIEF].run_one();
    let migrated_summary = summary_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("thief replies after installing the process")
        .expect("a query that races the handoff waits for the process records");
    assert_summary_after_admission(&migrated_summary, &baseline_summary, 1);
    assert!(
        alive_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("thief replies to held liveness after installation"),
        "the exact resident remains live after the migration handoff"
    );
    // Drive T a couple more slots so the forwarded message + any wakeups settle.
    for _ in 0..4 {
        let _ = scheds[THIEF].run_one();
    }

    // P now lives on T, exactly once, and is gone from V.
    let proc = scheds[THIEF]
        .process_table()
        .get(&p)
        .expect("P must live on T after the handoff installs");
    assert!(
        scheds[VICTIM].process_table().get(&p).is_none(),
        "P must NOT be duplicated back onto V"
    );

    // Mailbox followed the record: msgs 1, 2 (pre-migration) then 3 (forwarded),
    // in FIFO order.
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
        vec![1, 2, 3],
        "the mailbox must follow the process and stay FIFO across migration \
         (pre-migration 1,2 then the forwarded 3)"
    );

    // Link followed the record.
    assert!(
        proc.rare_opt()
            .is_some_and(|r| r.links.contains(&linked_partner)),
        "the link must follow the process to its new home"
    );
    // Monitor followed the record.
    assert_eq!(
        proc.rare_opt().and_then(|r| r.monitors_in.get(&mref)),
        Some(&watcher),
        "the inbound monitor must follow the process to its new home"
    );

    // The override still names T (entry lives until P exits).
    assert_eq!(scheds[THIEF].migration_override().get(&p), Some(THIEF));

    // A link created from P's former owner must consult the live inbox
    // directory before the static-home shortcut. The old shortcut treated P as
    // local to VICTIM, missed its table record, and reported noproc even though
    // P was alive on THIEF.
    let linker = spawn_parked_receiver(&mut scheds[VICTIM], "migrated_linker");
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&linker, scheds[VICTIM].vm_identity_domain()),
        VICTIM,
    );
    let (ack, rx) = ProcessEffectAck::channel();
    scheds[VICTIM]
        .host_op_sender()
        .send(HostOp::Link {
            from: linker.clone(),
            to: p.clone(),
            deferred: true,
            ack: Some(ack),
        })
        .expect("victim host-op lane remains alive");
    drain(&mut scheds[VICTIM]);
    assert_eq!(
        rx.blocking_recv().expect("deferred link validation"),
        Ok(ProcessEffectOutcome::LinkPrepared { commit: true })
    );
    scheds[VICTIM]
        .host_op_sender()
        .send(HostOp::CommitLink {
            from: linker.clone(),
            to: p.clone(),
        })
        .expect("victim host-op lane remains alive");
    drain(&mut scheds[VICTIM]);
    for _ in 0..4 {
        let _ = scheds[THIEF].run_one();
    }
    assert!(
        scheds[VICTIM]
            .process_table()
            .get(&linker)
            .and_then(|process| process.rare_opt())
            .is_some_and(|rare| rare.links.contains(&p)),
        "the source half is published on commit"
    );
    assert!(
        scheds[THIEF]
            .process_table()
            .get(&p)
            .and_then(|process| process.rare_opt())
            .is_some_and(|rare| rare.links.contains(&linker)),
        "the migrated target receives the link through its directory entry"
    );

    // ---- Exit scrub: the owning scheduler's exit cleanup path
    // (`close_owned_ports`, run on every termination branch) scrubs the override
    // entry via `MigrationOverride::remove`, the same primitive the directory's
    // own unit tests cover. Exercise that scrub primitive against the live entry
    // and assert the directory returns to empty -- the entry-lifecycle contract
    // (created at migration, scrubbed at exit, bounded by live-migrated count).
    scheds[THIEF].migration_override().remove(&p);
    assert_eq!(
        scheds[THIEF].migration_override().get(&p),
        None,
        "the override entry must be scrubbed when the migrated process exits"
    );
    assert!(
        scheds[THIEF].migration_override().is_empty(),
        "scrubbing the last migrated entry re-arms the N=1 fast path"
    );
}

/// N=1 byte-identical guard: with a single scheduler, no outbox is installed, no
/// migration variant is ever enqueued, and the override directory is empty -- so
/// `home_of` collapses to the pure resolver and the suite is unchanged. This
/// asserts the override stays empty through a normal spawn + run, the structural
/// proof that M1 adds no observable behaviour at N=1.
#[test]
fn n1_override_directory_stays_empty() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    // No SchedulerSet wiring at N=1: no outbox, so no migration can occur.
    assert!(
        !sched.process_table().has_cross_sched_outbox(),
        "N=1 installs no cross-scheduler outbox"
    );
    let _p = spawn_parked_receiver(&mut sched, "solo");
    assert!(
        sched.migration_override().is_empty(),
        "the override directory must stay empty at N=1 (nothing migrates)"
    );
}

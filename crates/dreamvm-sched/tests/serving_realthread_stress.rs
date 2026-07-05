//! HOP 8: the REAL-THREAD, fault-injection stress rig for the serving steal-flip
//! orphan (`docs/perf/experiments/serving-multisched-stall.md`).
//!
//! Gated on the `fault-inject` feature: the injection hooks this rig drives are
//! compiled OUT of the default build (the shipped scheduler hot path stays
//! hook-free), so the rig body (the [`rig`] module) only compiles + runs under that
//! feature. Under the default features this is an empty test binary. Run it with:
//!
//! ```text
//! cargo test -p dreamvm-sched --features fault-inject --test serving_realthread_stress
//! ```
//!
//! # What the seven prior hops did, and why this is different
//!
//! The serving steal-flip trips a ~1/36k migration-gated orphaned `gen_server:call`
//! reply: the reply is delivered, ingested and converted correctly (alias active),
//! staged in the mailbox at `save_ptr == tail`, but the parked selective `receive`
//! is never re-scanned -- so it surfaces ~27ms late in `handle_info` (a LOST
//! WAKEUP, not a lost message). Seven hops proved every MODELED slice robust:
//! single-stepped strand tests (a single-thread model) and `loom` (an exhaustive
//! model of a simplified thread/memory model). HOP 7's decisive lesson: `loom`'s
//! first cut modelled the wake as a bare `AtomicBool` and went falsely RED -- an
//! artifact that vanished under the real `Mutex`-backed channel. The model
//! *abstracts away the real timing*. So if the orphan is real, it lives in
//! genuine real-thread timing the models cannot capture.
//!
//! # What this rig does (the tool the prior hops did NOT try)
//!
//! Three REAL `Scheduler`s on three REAL OS threads, wired exactly as production
//! (`build_with_home_of` installs the cross-scheduler outbox + the ADR-0022 inbox
//! directory + the migration-stable producers + the steal state + the wakers).
//! Per iteration it drives the EXACT live shape, with each actor on its own thread
//! so they genuinely race:
//!
//!   * scheduler 0 (the victim `X`) spawns a fresh CONSUMING receiver `A` parked in
//!     a `receive` (the gen-call caller awaiting its reply);
//!   * scheduler 1 (the thief `Y`) requests a steal of `A` (the real
//!     `MigrateRequest` -> `grant_migration` -> pack -> route -> `install_migration`
//!     handoff, executed across the X and Y threads);
//!   * scheduler 2 (the replier `Z`) sends the reply to `A` via the REAL
//!     cross-scheduler producer path (`try_route_cross_sched` ->
//!     `deliver_cross_sched_via_producer`: stage into `A`'s producer + post the
//!     payload-free `Wake` to `A`'s resolved home);
//!
//! all three fired concurrently so the reply/wake races the migration handoff. Then
//! it drives every scheduler to GLOBAL QUIESCENCE and checks the orphan directly:
//! at true quiescence a correctly-delivered reply must have woken `A`, so `A` ran
//! its `receive`, consumed the reply, and EXITED. If `A` is still resident and
//! parked (`Waiting`) with the reply sitting in its mailbox, its wakeup was LOST --
//! nothing else will ever wake it. That is the orphan, and quiescence makes the
//! detection timing-free (no 27ms threshold, no flake).
//!
//! # Fault injection widens the 1/36k window to ~1/N
//!
//! `dreamvm_resources::fault_inject` stalls (never reorders) the calling thread at
//! the exact suspect seams the prior hops flagged -- stage-vs-wake, migration
//! transit, the status-flip-vs-wake TOCTOU, and wake-vs-ingest. A sweep arms each
//! point in turn (and a couple together) so the losing interleaving, if it exists,
//! happens frequently enough to root-cause. A correct implementation is robust to
//! arbitrary delays at these points; a delay that produces an orphan reveals a real
//! ordering bug, it does not create one.

/// The whole rig, gated on `fault-inject` so the default build is an empty test
/// binary (and the shipped hot path carries no injection hooks). `#[test]`
/// functions inside this module are discovered + run by the harness as usual.
#[cfg(feature = "fault-inject")]
mod rig {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
    use dreamvm_process::ProcessStatus;
    use dreamvm_resources::fault_inject::{self, Point};
    use dreamvm_sched::{
        CrossSchedSignal, EntryPoint, RunResult, Scheduler, SchedulerSet, SpawnOpts,
    };
    use dreamvm_term::{Pid as DreamPid, Term};
    use erly_symbols::Pid as ErlPid;

    const VICTIM: usize = 0;
    const THIEF: usize = 1;
    const REPLIER: usize = 2;
    const N: usize = 3;

    /// The fault-injection state is process-GLOBAL, so the two tests in this binary
    /// must not run concurrently or they cross-contaminate each other's arming. This
    /// mutex serialises them (cargo runs a binary's tests on parallel threads by
    /// default). Each test holds it for its whole body.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    // -----------------------------------------------------------------------------
    // The consuming receiver fixture (a gen-call caller parked awaiting its reply).
    // -----------------------------------------------------------------------------

    /// A CONSUMING receiver: `receive Msg -> ok end` -- `LoopRec` peeks, `RemoveMessage`
    /// dequeues the matched message, `Return` exits the process. Parked (`Waiting`) with
    /// an empty mailbox until a message arrives. When woken it re-scans, consumes the
    /// reply, and EXITS -- so a consumed reply removes `A` from the table entirely, and
    /// an ORPHANED reply (lost wakeup) leaves `A` resident + `Waiting` with the reply
    /// still in its mailbox. That presence/absence split is the timing-free orphan
    /// oracle. (Same shape as `migration_mailbox_strand.rs::recv_consume_module`.)
    fn recv_consume_module(
        atoms: &AtomTable,
        suffix: &str,
    ) -> (DreamModule, dreamvm_term::AtomIndex) {
        let mod_name = atoms
            .intern(&format!("rt_consume_{suffix}"))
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

    /// Spawn a consuming receiver on `sched`, drive it until it parks (`Waiting`) AND
    /// its spawn intent drains so it is published into the shared inbox directory (the
    /// replier resolves the producer through the directory). Returns the pid.
    fn spawn_parked_consumer(sched: &mut Scheduler, suffix: &str) -> ErlPid {
        let (module, func) = recv_consume_module(sched.atom_table(), suffix);
        let pid = sched.spawn(
            module,
            EntryPoint {
                function: func,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        // Drive to quiescence: the process runs to its `Wait` (parks) and the slot-tail
        // `drain_spawn_intents` publishes it into the directory. A trivial process needs
        // only a couple slots; 32 is generous headroom.
        for _ in 0..32 {
            if let RunResult::Drained = sched.run_one() {
                break;
            }
        }
        pid
    }

    // -----------------------------------------------------------------------------
    // The worker: one thread owns one scheduler and services commands.
    // -----------------------------------------------------------------------------

    /// A snapshot of `A`'s residency on a scheduler: whether the pid is present, and if
    /// so whether it is parked (`Waiting`) and how many messages sit in its mailbox.
    #[derive(Debug, Clone, Copy)]
    struct Residency {
        present: bool,
        waiting: bool,
        mailbox_len: usize,
    }

    enum Cmd {
        /// Spawn a fresh consuming receiver, park it, publish it, and report its pid.
        Spawn {
            suffix: String,
            ack: Sender<ErlPid>,
        },
        /// Enqueue a real `MigrateRequest` for `pid` onto `victim_home`'s inbox, so that
        /// victim grants + packs + routes the handoff to this scheduler (the thief).
        RequestSteal {
            pid: ErlPid,
            victim_home: usize,
            thief_home: usize,
            ack: Sender<()>,
        },
        /// Stage the reply to `pid` via the real cross-scheduler producer path, then run
        /// `slots` scheduler slots (so the staging genuinely overlaps the sibling
        /// threads' migration handoff).
        ReplyThenRun {
            pid: ErlPid,
            seq: i64,
            slots: usize,
            ack: Sender<()>,
        },
        /// Run `slots` scheduler slots; report whether any progress was made (a
        /// non-`Drained` slot or a non-empty cross-scheduler inbox), i.e. NOT quiet.
        RunBurst {
            slots: usize,
            ack: Sender<bool>,
        },
        /// Report `A`'s residency on this scheduler.
        Report {
            pid: ErlPid,
            ack: Sender<Residency>,
        },
        /// Read the VM-global cross-table migration counter (shared `Environment`).
        MigrationCount {
            ack: Sender<u64>,
        },
        Shutdown,
    }

    fn spawn_worker(mut sched: Scheduler, home: usize, rx: Receiver<Cmd>) -> JoinHandle<()> {
        std::thread::Builder::new()
            .name(format!("rt-sched-{home}"))
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        Cmd::Spawn { suffix, ack } => {
                            let pid = spawn_parked_consumer(&mut sched, &suffix);
                            let _ = ack.send(pid);
                        }
                        Cmd::RequestSteal {
                            pid,
                            victim_home,
                            thief_home,
                            ack,
                        } => {
                            // The real steal request: the thief enqueues a
                            // `MigrateRequest` onto the victim's inbox (and pokes it).
                            // The victim grants it under its own `&mut` on the victim
                            // thread next burst.
                            sched.process_table().route_migration_to(
                                victim_home,
                                CrossSchedSignal::MigrateRequest {
                                    pid: DreamPid::new(pid),
                                    requester_home: thief_home,
                                },
                            );
                            let _ = ack.send(());
                        }
                        Cmd::ReplyThenRun {
                            pid,
                            seq,
                            slots,
                            ack,
                        } => {
                            // The real reply: a cross-scheduler `Send` that (A being
                            // sibling-owned + a directory installed) takes the ADR-0022
                            // producer path -- stage into A's migration-stable producer,
                            // post the payload-free `Wake` to A's resolved home.
                            sched
                                .process_table()
                                .try_route_cross_sched(CrossSchedSignal::Send {
                                    target: DreamPid::new(pid),
                                    msg: Term::from(seq),
                                    token: dreamvm_sched::StagedToken::Preserve,
                                    priority: false,
                                });
                            for _ in 0..slots {
                                let _ = sched.run_one();
                            }
                            let _ = ack.send(());
                        }
                        Cmd::RunBurst { slots, ack } => {
                            let mut progressed = false;
                            for _ in 0..slots {
                                if !matches!(sched.run_one(), RunResult::Drained) {
                                    progressed = true;
                                }
                            }
                            if !sched.cross_sched_inbox_is_empty() {
                                progressed = true;
                            }
                            let _ = ack.send(progressed);
                        }
                        Cmd::Report { pid, ack } => {
                            let res = match sched.process_table().get(&pid) {
                                Some(p) => Residency {
                                    present: true,
                                    waiting: p.status == ProcessStatus::Waiting,
                                    mailbox_len: p.inbox.peek_all().len(),
                                },
                                None => Residency {
                                    present: false,
                                    waiting: false,
                                    mailbox_len: 0,
                                },
                            };
                            let _ = ack.send(res);
                        }
                        Cmd::MigrationCount { ack } => {
                            let _ = ack.send(sched.migration_count());
                        }
                        Cmd::Shutdown => break,
                    }
                }
            })
            .expect("spawn worker thread")
    }

    // -----------------------------------------------------------------------------
    // Orchestrator: holds the command channels, drives iterations, detects orphans.
    // -----------------------------------------------------------------------------

    struct Orchestrator {
        tx: Vec<Sender<Cmd>>,
        handles: Vec<JoinHandle<()>>,
    }

    impl Orchestrator {
        fn build() -> Self {
            // Explicit placement resolver: every fresh consumer spawns on the VICTIM
            // (scheduler 0), so the pure resolver homes an un-migrated pid on 0. The M1
            // override wrapper (layered by `build_with_home_of`) takes over once a pid
            // migrates, so a stolen A resolves to the thief. Steal is ENABLED (the whole
            // point -- real migration machinery), but migrations are DRIVEN by our
            // explicit `MigrateRequest`s (the idle-arm probe also runs; both exercise the
            // same grant/pack/install path).
            let placement: Arc<Mutex<std::collections::HashMap<ErlPid, usize>>> =
                Arc::new(Mutex::new(std::collections::HashMap::new()));
            let placement_for_resolver = Arc::clone(&placement);
            let primary = Scheduler::new(AtomTable::default(), BifTable::new());
            let set = SchedulerSet::build_with_home_of(
                primary,
                N,
                Arc::new(move |pid: &ErlPid| {
                    *placement_for_resolver
                        .lock()
                        .expect("placement poisoned")
                        .get(pid)
                        .unwrap_or(&VICTIM)
                }),
            );
            assert_eq!(set.len(), N);

            let schedulers = set.into_schedulers();
            let mut tx = Vec::with_capacity(N);
            let mut handles = Vec::with_capacity(N);
            for (home, sched) in schedulers.into_iter().enumerate() {
                let (ctx, crx) = channel();
                handles.push(spawn_worker(sched, home, crx));
                tx.push(ctx);
            }
            Orchestrator { tx, handles }
        }

        fn send(&self, home: usize, cmd: Cmd) {
            self.tx[home].send(cmd).expect("worker alive");
        }

        /// The VM-global migration counter (read on any worker -- it is shared state).
        fn migration_count(&self) -> u64 {
            let (a, r) = channel();
            self.send(VICTIM, Cmd::MigrationCount { ack: a });
            r.recv().expect("migration-count ack")
        }

        /// Global quiescence: repeatedly burst every scheduler concurrently until no
        /// scheduler makes progress for two consecutive rounds (cross-thread wake
        /// ripples -- e.g. a forwarded stale-home `Wake` -- need a round to settle).
        /// Bounded so a genuine hang (an orphan) does not loop forever.
        fn settle_to_quiescence(&self) {
            let mut quiet_rounds = 0;
            for _ in 0..2000 {
                let mut acks = Vec::with_capacity(N);
                for home in 0..N {
                    let (a, r) = channel();
                    self.send(home, Cmd::RunBurst { slots: 48, ack: a });
                    acks.push(r);
                }
                let mut any_progress = false;
                for r in acks {
                    if r.recv().expect("burst ack") {
                        any_progress = true;
                    }
                }
                if any_progress {
                    quiet_rounds = 0;
                } else {
                    quiet_rounds += 1;
                    if quiet_rounds >= 2 {
                        return;
                    }
                }
            }
        }

        fn report(&self, home: usize, pid: &ErlPid) -> Residency {
            let (a, r) = channel();
            self.send(
                home,
                Cmd::Report {
                    pid: pid.clone(),
                    ack: a,
                },
            );
            r.recv().expect("report ack")
        }

        fn shutdown(self) {
            for t in &self.tx {
                let _ = t.send(Cmd::Shutdown);
            }
            for h in self.handles {
                let _ = h.join();
            }
        }
    }

    /// The outcome of one iteration.
    #[derive(Debug, Default, Clone, Copy)]
    struct IterOutcome {
        migrated: bool,
        orphan: bool,
        orphan_detail: Option<Residency>,
    }

    /// Drive ONE race iteration and return its outcome.
    fn run_iteration(orch: &Orchestrator, seq: i64) -> IterOutcome {
        // 1. Spawn a fresh consuming receiver A on the victim, parked + published.
        let (a, r) = channel();
        orch.send(
            VICTIM,
            Cmd::Spawn {
                suffix: format!("i{seq}"),
                ack: a,
            },
        );
        let pid = r.recv().expect("spawn ack");

        let mig_before = orch.migration_count();

        // 2. Arm the steal: the thief enqueues a real MigrateRequest onto the victim's
        //    inbox (this returns as soon as it is enqueued; the victim grants it during
        //    the concurrent burst below).
        let (a, r) = channel();
        orch.send(
            THIEF,
            Cmd::RequestSteal {
                pid: pid.clone(),
                victim_home: VICTIM,
                thief_home: THIEF,
                ack: a,
            },
        );
        r.recv().expect("steal-request ack");

        // 3. FIRE THE RACE: all three threads run concurrently -- the victim grants +
        //    packs + routes the handoff, the thief installs, and the replier stages the
        //    reply + posts the wake, all overlapping. We send all three commands, THEN
        //    collect, so they genuinely run at once.
        let mut acks = Vec::with_capacity(N);
        // Victim + thief burst hard through the handoff.
        for home in [VICTIM, THIEF] {
            let (a, r) = channel();
            orch.send(home, Cmd::RunBurst { slots: 64, ack: a });
            acks.push(r);
        }
        // Replier stages the reply, then bursts -- all three threads now overlap.
        let (reply_ack_tx, reply_ack_rx) = channel();
        orch.send(
            REPLIER,
            Cmd::ReplyThenRun {
                pid: pid.clone(),
                seq,
                slots: 64,
                ack: reply_ack_tx,
            },
        );
        // Wait for the two migration bursts, then the replier -- the race has played out.
        for br in acks.drain(..) {
            let _ = br.recv().expect("race burst ack");
        }
        reply_ack_rx.recv().expect("reply-then-run ack");

        // 4. Settle to global quiescence (flush forwarded wakes + any transit buffer).
        orch.settle_to_quiescence();

        let mig_after = orch.migration_count();
        let migrated = mig_after > mig_before;

        // 5. Detect the orphan. A correctly-woken A consumed the reply and EXITED, so it
        //    is absent from BOTH tables. If it lingers -- present + Waiting with the
        //    reply still in its mailbox -- its wakeup was lost: the orphan.
        let on_victim = orch.report(VICTIM, &pid);
        let on_thief = orch.report(THIEF, &pid);
        let resident = if on_thief.present {
            Some(on_thief)
        } else if on_victim.present {
            Some(on_victim)
        } else {
            None
        };

        match resident {
            None => IterOutcome {
                migrated,
                orphan: false,
                orphan_detail: None,
            },
            Some(res) => {
                // Resident + parked + non-empty mailbox at true quiescence == orphan.
                // (Resident + running/runnable would be a not-yet-settled artifact, but
                // quiescence rules that out; we still record the detail either way.)
                let orphan = res.waiting && res.mailbox_len > 0;
                IterOutcome {
                    migrated,
                    orphan,
                    orphan_detail: Some(res),
                }
            }
        }
    }

    /// Run `iters` race iterations under whatever fault-injection arming is currently in
    /// force, returning (migrations observed, orphans observed, first orphan detail).
    fn stress(orch: &Orchestrator, iters: i64) -> (u64, u64, Option<Residency>) {
        let mut migrations = 0u64;
        let mut orphans = 0u64;
        let mut first: Option<Residency> = None;
        for seq in 0..iters {
            let out = run_iteration(orch, seq + 1);
            if out.migrated {
                migrations += 1;
            }
            if out.orphan {
                orphans += 1;
                if first.is_none() {
                    first = out.orphan_detail;
                }
                // Loud, immediate: the whole point is to surface the reproduction.
                eprintln!(
                    "ORPHAN at iter {seq}: {:?} (migrations so far {migrations})",
                    out.orphan_detail
                );
            }
        }
        (migrations, orphans, first)
    }

    // -----------------------------------------------------------------------------
    // The tests: a fault-injection sweep + a clean baseline.
    // -----------------------------------------------------------------------------

    /// Iterations per armed point. Tuned so the whole sweep runs in well under a
    /// minute on a loaded box while giving a widened (~1/10) window many thousands of
    /// chances to trip. Overridable via `RT_STRESS_ITERS` for a deeper soak.
    fn iters() -> i64 {
        std::env::var("RT_STRESS_ITERS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(800)
    }

    /// Spin intensity for an armed point (how hard it stalls). Overridable via
    /// `RT_STRESS_INTENSITY`.
    fn intensity() -> u32 {
        std::env::var("RT_STRESS_INTENSITY")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(2_000)
    }

    /// The full sweep: for each suspect seam (and a couple of combinations), arm the
    /// fault-injection point(s), run the stress, and assert ZERO orphans. A single
    /// orphan anywhere is the long-hunted reproduction -- the test fails LOUD with the
    /// resident detail so the interleaving can be root-caused.
    #[test]
    fn realthread_migration_reply_race_never_orphans_under_fault_injection() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        fault_inject::disarm_all();
        let orch = Orchestrator::build();
        let it = iters();
        let inten = intensity();

        // Each entry: (label, points-to-arm). One point at a time isolates which seam
        // (if any) is load-bearing; the combinations stress the cross-seam interaction.
        let sweeps: &[(&str, &[Point])] = &[
            ("baseline-no-injection", &[]),
            ("stage-before-wake", &[Point::AfterStageBeforeWake]),
            ("migration-transit", &[Point::MigrationTransit]),
            (
                "status-flip-before-wake",
                &[Point::AfterStatusFlipBeforeWake],
            ),
            ("before-wake-ingest", &[Point::BeforeWakeIngest]),
            (
                "transit+stage",
                &[Point::MigrationTransit, Point::AfterStageBeforeWake],
            ),
            (
                "transit+statusflip",
                &[Point::MigrationTransit, Point::AfterStatusFlipBeforeWake],
            ),
            (
                "stage+statusflip",
                &[
                    Point::AfterStageBeforeWake,
                    Point::AfterStatusFlipBeforeWake,
                ],
            ),
        ];

        let mut total_migrations = 0u64;
        let mut total_orphans = 0u64;
        let mut first_orphan: Option<(String, Residency)> = None;

        for (label, points) in sweeps {
            fault_inject::disarm_all();
            for p in *points {
                fault_inject::arm(*p, inten);
            }
            let (migrations, orphans, first) = stress(&orch, it);
            eprintln!(
                "[{label}] iters={it} migrations={migrations} orphans={orphans} \
             (intensity={inten})"
            );
            total_migrations += migrations;
            total_orphans += orphans;
            if orphans > 0 && first_orphan.is_none() {
                first_orphan = first.map(|r| ((*label).to_string(), r));
            }
        }
        fault_inject::disarm_all();

        eprintln!(
            "SWEEP TOTAL: migrations={total_migrations} orphans={total_orphans} \
         (across {} sweeps x {it} iters)",
            sweeps.len()
        );

        orch.shutdown();

        // Guard against a vacuous pass: if NO migration ever happened, the rig did not
        // exercise the seam and a 0-orphan result is meaningless.
        assert!(
            total_migrations > 0,
            "vacuous: no migration was observed across the whole sweep -- the rig did \
         not exercise the migration/reply seam"
        );

        assert_eq!(
            total_orphans, 0,
            "REPRODUCED the serving orphan on the real-thread rig: a delivered reply \
         left its consuming receiver parked (Waiting) with the reply stranded in \
         its mailbox at global quiescence -- a lost wakeup. First: {first_orphan:?}"
        );
    }

    /// TEETH CHECK (negative control): with the migration wakeup deliberately
    /// SWALLOWED (`fault_inject::set_swallow_migration_wakes`), a reply delivered via
    /// the migration re-ingest / stale-home-wake path lands in the mailbox but its
    /// wakeup is dropped -- the exact lost-wakeup orphan the investigation hunts. This
    /// MUST produce orphans; if it does not, the rig cannot see the class and the green
    /// sweep above would be vacuous. This is the real-thread analogue of HOP 7's loom
    /// `#[should_panic]` swallowed-flip control that proved that harness had teeth.
    #[test]
    fn teeth_check_swallowed_migration_wake_orphans_the_parked_receiver() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        fault_inject::disarm_all();
        let orch = Orchestrator::build();

        // Swallow the migration wakeups + widen the transit window so a good fraction of
        // replies ride the (now wake-less) re-ingest / forwarded-wake path.
        fault_inject::set_swallow_migration_wakes(true);
        fault_inject::arm(Point::MigrationTransit, intensity());

        // A modest run is plenty: if the rig has teeth, orphans appear quickly.
        let it = std::cmp::min(iters(), 500);
        let (migrations, orphans, first) = stress(&orch, it);

        fault_inject::disarm_all();
        orch.shutdown();

        eprintln!(
            "[teeth-check] iters={it} migrations={migrations} orphans={orphans} first={first:?}"
        );
        assert!(
            migrations > 0,
            "vacuous teeth check: no migration happened, so the swallow was never exercised"
        );
        assert!(
            orphans > 0,
            "TEETH CHECK FAILED: swallowing the migration wakeup produced NO orphan -- \
         the rig cannot detect the lost-wakeup class, so the green sweep is vacuous"
        );
    }
}

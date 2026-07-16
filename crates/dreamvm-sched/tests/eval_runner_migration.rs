//! Migration-locality regression for off-VM eval runners.
//!
//! An eval runner completes through scheduler-owned bookkeeping: its
//! `ApplyResultRoute::EvalAlias` and `eval_runners` entry live on the scheduler
//! which admitted the eval. Moving the runner to a sibling would separate it
//! from that completion state, leaving the reply alias and route behind.
//!
//! This test uses the committed `node_eval_probe.beam` fixture. A parked
//! co-runner lets the test steal the eval runner's real run-queue token before
//! injecting the same `MigrateRequest` a sibling would send. The owner must
//! decline the migration, run the eval locally, and consume both pieces of
//! completion bookkeeping.

use std::sync::Arc;

use crossbeam_deque::Steal;
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::{CompletionSender, SpawnOpts};
use dreamvm_sched::{CrossSchedSignal, EntryPoint, Scheduler, SchedulerSet};
use dreamvm_term::{Pid as DreamPid, ReprView, Term};
use erly_symbols::Atom;
use tokio::sync::oneshot;

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn atom(name: &str) -> Atom {
    name.parse::<Atom>().expect("valid atom")
}

fn load_probe(scheduler: &mut Scheduler) -> DreamModule {
    let bytes = dreamvm_test_fixtures::fixture_bytes("node_eval_probe");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse committed node_eval_probe.beam");
    let module = lower(
        &repr,
        &TableLowerer(scheduler.atom_table()),
        &BifTable::new(),
    )
    .expect("lower node_eval_probe");
    scheduler.register_module(Arc::new(module.clone()));
    module
}

#[test]
fn eval_runner_stays_with_its_completion_route_during_migration() {
    const OWNER: usize = 0;
    const REQUESTER: usize = 1;

    let mut primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let probe = load_probe(&mut primary);
    let set = SchedulerSet::build(primary, 2);
    let mut schedulers = set.into_schedulers();
    for scheduler in &mut schedulers {
        scheduler.set_steal_enabled(false);
    }

    // Seat a real BEAM process ahead of the eval runner. Its first slot parks
    // in `receive after infinity`, leaving only the eval runner runnable.
    let stuck = schedulers[OWNER]
        .atom_table()
        .intern("stuck")
        .expect("intern stuck");
    let parked = schedulers[OWNER].spawn(
        probe,
        EntryPoint {
            function: stuck,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let eval = schedulers[OWNER].eval_handle();
    let alias = eval.mint_alias();
    let (tx, mut rx) = oneshot::channel();
    eval.try_request(
        alias.clone(),
        CompletionSender::new(move |term| {
            let _ = tx.send(term);
        }),
        atom("node_eval_probe"),
        atom("add"),
        vec![
            dreamvm_term::OffHeapTerm::detach(&Term::int(20)),
            dreamvm_term::OffHeapTerm::detach(&Term::int(22)),
        ],
    )
    .expect("eval queued");

    // The host-op drain spawns the eval runner; the older process consumes the
    // slot and parks, so the runner is now the sole normal-lane candidate.
    let _ = schedulers[OWNER].run_one();
    assert_eq!(schedulers[OWNER].off_vm_eval_runner_count(), 1);
    assert!(schedulers[OWNER].process_table().contains(&parked));
    assert!(schedulers[OWNER].process_table().has_channel_alias(&alias));

    // Reproduce the real pull path: a sibling steals the queue token, then asks
    // the owner to transfer the records. `grant_migration` must restore that
    // token when scheduler-local completion ownership pins the runner.
    let runner = match schedulers[OWNER].pool_stealers().normal.steal() {
        Steal::Success((pid, _)) => pid,
        other => panic!("expected to steal the eval runner, got {other:?}"),
    };
    assert_ne!(runner, parked, "the parked process has no run-queue token");
    schedulers[OWNER]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: DreamPid::new(runner.clone()),
            requester_home: REQUESTER,
        });

    for _ in 0..64 {
        let _ = schedulers[OWNER].run_one();
        let _ = schedulers[REQUESTER].run_one();
        if let Ok(reply) = rx.try_recv() {
            let reply = reply.into_term();
            let ReprView::Tuple(parts) = reply.view() else {
                panic!("eval reply must be {{Ref, Outcome}}, got {reply:?}");
            };
            let ReprView::Tuple(outcome) = parts[1].view() else {
                panic!("eval outcome must be {{return, 42}}, got {:?}", parts[1]);
            };
            assert_eq!(outcome[0], Term::atom(Atom::known("return")));
            assert_eq!(outcome[1], Term::int(42));
            assert!(schedulers[OWNER].process_table().contains(&parked));
            assert!(schedulers[OWNER].process_table().get(&runner).is_none());
            assert!(schedulers[REQUESTER].process_table().get(&runner).is_none());
            assert_eq!(schedulers[OWNER].off_vm_eval_runner_count(), 0);
            assert!(!schedulers[OWNER].process_table().has_channel_alias(&alias));
            return;
        }
    }

    panic!(
        "eval runner did not complete; owner_runners={}, alias_live={}",
        schedulers[OWNER].off_vm_eval_runner_count(),
        schedulers[OWNER].process_table().has_channel_alias(&alias)
    );
}

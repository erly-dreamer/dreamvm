// R3 drive-pass diagnostic bench (substrate delta R3 gate).
//
// The R3 instrumentation adds an `Instant` pair around the native-process
// drive pass plus per-host timing + reduction attribution keyed by native
// type. This bench is the gate the spec names: it isolates
// `drive_rust_hosts` (via the `drive_rust_hosts_for_bench` hook) so the added
// cost is visible without the rest of `run_one` drowning it out.
//
// Three workloads:
//
//   empty_pass    -- a scheduler with NO installed host. `drive_rust_hosts`
//                    early-returns before touching the ledger, so this must
//                    stay at ~nothing: the guard that the no-host slot (every
//                    compute workload) pays zero for the instrumentation.
//
//   idle_hosts    -- N installed hosts, all with empty mailboxes. This is the
//                    steady-state common case: most slots the hosts have no
//                    message, yet the pass still pays `type_name()` + two
//                    `Instant::now()` + one ledger upsert PER HOST. The number
//                    that answers "does per-host instrumentation cost too much
//                    per slot".
//
//   busy_hosts    -- N installed hosts, each re-fed one message per iteration
//                    (via `iter_batched`), so the timed region includes the
//                    dispatch + reduction charge. Shows the accounting cost on
//                    the path that actually does work.
//
// Per project law, a regression verdict needs hardware counters
// (`scripts/perf-counters.sh` instructions:u), not criterion wall alone; the
// criterion numbers here are the shape, the counters are the verdict.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{RootRustHostConfig, Scheduler};
use dreamvm_term::{OwnedTerm, Pid as DreamPid};

/// A minimal native process: consumes each message, replies nothing. The drive
/// pass charges it one reduction per message regardless of body.
struct Sink;
impl RustProcess for Sink {
    fn handle_message_owned(&mut self, _msg: OwnedTerm) -> Vec<OwnedTerm> {
        Vec::new()
    }
}

/// Number of installed hosts for the N-hosts workloads. Matches the real
/// supervisor fleet order of magnitude (file / global / code / io / erpc /
/// net_kernel).
const N_HOSTS: usize = 6;

fn fresh_scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock")
}

/// A scheduler with `N_HOSTS` installed `Sink` hosts; returns their pids too.
fn scheduler_with_hosts() -> (Scheduler, Vec<DreamPid>) {
    let mut sched = fresh_scheduler();
    let mut pids = Vec::with_capacity(N_HOSTS);
    for _ in 0..N_HOSTS {
        let pid = sched
            .admit_root_rust_host(Sink, RootRustHostConfig::new(SpawnOpts::default(), "bench"))
            .expect("benchmark process capacity");
        pids.push(pid);
    }
    (sched, pids)
}

fn bench_drive_pass(c: &mut Criterion) {
    let mut group = c.benchmark_group("drive_pass");

    // empty_pass: no hosts -> the early-return guard.
    group.bench_function("empty_pass", |b| {
        let mut sched = fresh_scheduler();
        b.iter(|| {
            sched.drive_rust_hosts_for_bench();
            black_box(sched.drive_ledger().passes());
        });
    });

    // idle_hosts: N hosts, empty mailboxes -> per-host instrumentation cost.
    group.bench_function("idle_hosts", |b| {
        let (mut sched, _pids) = scheduler_with_hosts();
        b.iter(|| {
            sched.drive_rust_hosts_for_bench();
            black_box(sched.drive_ledger().passes());
        });
    });

    // busy_hosts: N hosts, one message re-fed per host each iteration.
    // `iter_batched_ref` hands the routine a `&mut Scheduler` so the (heavy)
    // Scheduler drop happens in the batched teardown, OUTSIDE the timed region
    // -- otherwise it dwarfs the drive pass we are measuring.
    group.bench_function("busy_hosts", |b| {
        b.iter_batched_ref(
            || {
                let (mut sched, pids) = scheduler_with_hosts();
                for pid in &pids {
                    assert!(sched.test_deliver_owned_message(
                        pid,
                        OwnedTerm::portable_small(1).expect("small benchmark message"),
                    ));
                }
                sched
            },
            |sched| {
                sched.drive_rust_hosts_for_bench();
                black_box(sched.drive_ledger().passes());
            },
            BatchSize::SmallInput,
        );
    });

    group.finish();
}

criterion_group!(benches, bench_drive_pass);
criterion_main!(benches);

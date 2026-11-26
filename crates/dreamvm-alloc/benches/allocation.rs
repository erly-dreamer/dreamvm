//! Fixed-work allocation workloads for comparing builds under `perf stat`.
//!
//! Each workload does the same work on every run, so instruction counts are
//! comparable between builds. Run one with:
//!
//! ```text
//! cargo bench -p dreamvm-alloc --bench allocation --no-run
//! perf stat -e instructions:u,cycles:u -r 5 <bench binary> <workload>
//! ```
//!
//! Workloads:
//!
//! - `tracked`: small allocate/free pairs inside a scope. Uses placement with
//!   opted-in jemalloc threads and the address index with System.
//! - `tracked_nocache`: `tracked` on a thread that did not opt in to explicit
//!   thread caches.
//! - `host`: the same pairs with no scope (the free path for untracked
//!   blocks), with nothing tracked.
//! - `host_busy`: `host` while thousands of tracked blocks stay live, as in a
//!   running VM. The retained blocks occupy origin arenas when placed and
//!   populate the address index otherwise.
//! - `tracked_growth`: growing a `Vec` by pushes inside a scope (tracked
//!   resize through the global allocator).
//! - `handle_growth`: growing a `Vec` in an `OriginAllocator` handle (direct
//!   resize).
//! - `threads`: eight threads doing `tracked` work in one category at once.
//!   The System configuration exercises shard locks. Both configurations
//!   update the category counter.
//! - `threads_host`: the same threads with no scope (the backend allocator
//!   and the untracked free path, without the category counter).
//! - `threads_nocache`: `threads` with threads that did not opt in to explicit
//!   thread caches (for example, Tokio workers). The jemalloc configuration
//!   takes the indexed path for global allocations.
//! - `threads_growth`: eight threads splitting `tracked_growth` in one
//!   category (tracked resizes from several threads at once).

#![allow(missing_docs)]

use std::hint::black_box;

use allocator_api2::vec::Vec as HandleVec;
use dreamvm_alloc::{AllocationCategory, Allocator, VmAccounting, capture_allocator};

// `--features jemalloc` benches the CLI's configuration: jemalloc behind the
// origin-arena provider. Without it the backend is the system allocator behind
// the slim index.
#[cfg(not(all(feature = "jemalloc", unix, target_pointer_width = "64")))]
#[global_allocator]
static GLOBAL: Allocator<std::alloc::System> = Allocator::system();

#[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
#[global_allocator]
static GLOBAL: Allocator<tikv_jemallocator::Jemalloc> =
    Allocator::from_allocator(tikv_jemallocator::Jemalloc);

/// What a scheduler thread does at start: keep explicit thread caches for the
/// origins it allocates in. A no-op for every other backend.
fn scheduler_thread() {
    dreamvm_alloc::use_thread_caches();
}

const PAIRS: usize = 2_000_000;
const GROWTH_LEN: usize = 65_536;
const GROWTH_ROUNDS: usize = 200;
const THREADS: usize = 8;

fn pairs(count: usize) {
    for index in 0..count {
        drop(black_box(Box::new([index as u8; 48])));
    }
}

fn growth() {
    for _ in 0..GROWTH_ROUNDS {
        let mut values = Vec::new();
        for index in 0..GROWTH_LEN {
            values.push(black_box(index as u64));
        }
        black_box(values);
    }
}

fn handle_growth() {
    for _ in 0..GROWTH_ROUNDS {
        let mut values = HandleVec::new_in(capture_allocator());
        for index in 0..GROWTH_LEN {
            values.push(black_box(index as u64));
        }
        black_box(values);
    }
}

fn main() {
    let workload = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "tracked".to_owned());
    let observation = GLOBAL
        .observe_global()
        .expect("the bench installs the observing allocator");
    let accounting = VmAccounting::new();
    accounting.certify_complete_contexts(observation);
    let processes = accounting.context(AllocationCategory::Processes);
    if workload != "tracked_nocache" {
        scheduler_thread();
    }
    match workload.as_str() {
        "tracked" => processes.with_scope(|| pairs(PAIRS)),
        "host" => pairs(PAIRS),
        "host_busy" => {
            let live: Vec<Box<[u8; 64]>> =
                processes.with_scope(|| (0..4096).map(|_| Box::new([0_u8; 64])).collect());
            // Control: the retained blocks must be charged while the host
            // work runs, or the final conservation check says nothing about
            // what the busy setup was doing. The collector's own buffer is
            // the only other charge inside the closed scope.
            let held = accounting.snapshot().unwrap().processes;
            let expected_held =
                live.len() * 64 + live.capacity() * std::mem::size_of::<Box<[u8; 64]>>();
            assert_eq!(
                held, expected_held,
                "the retained blocks and collector buffer stay charged during the host work"
            );
            pairs(PAIRS);
            assert_eq!(
                accounting.snapshot().unwrap().processes,
                held,
                "the retained charge survives the busy host work"
            );
            processes.with_scope(|| drop(live));
        }
        "tracked_growth" => processes.with_scope(growth),
        "handle_growth" => processes.with_scope(handle_growth),
        "tracked_nocache" => processes.with_scope(|| pairs(PAIRS)),
        "threads" => std::thread::scope(|scope| {
            for _ in 0..THREADS {
                let context = processes.clone();
                scope.spawn(move || {
                    scheduler_thread();
                    context.with_scope(|| pairs(PAIRS / THREADS));
                });
            }
        }),
        "threads_nocache" => std::thread::scope(|scope| {
            for _ in 0..THREADS {
                let context = processes.clone();
                scope.spawn(move || context.with_scope(|| pairs(PAIRS / THREADS)));
            }
        }),
        "threads_growth" => std::thread::scope(|scope| {
            for _ in 0..THREADS {
                let context = processes.clone();
                scope.spawn(move || {
                    scheduler_thread();
                    context.with_scope(|| {
                        for _ in 0..GROWTH_ROUNDS / THREADS {
                            let mut values = Vec::new();
                            for index in 0..GROWTH_LEN {
                                values.push(black_box(index as u64));
                            }
                            black_box(values);
                        }
                    });
                });
            }
        }),
        "threads_host" => std::thread::scope(|scope| {
            for _ in 0..THREADS {
                scope.spawn(|| pairs(PAIRS / THREADS));
            }
        }),
        other => panic!("unknown workload {other}"),
    }
    assert_eq!(
        accounting.snapshot().unwrap().total,
        0,
        "every charge was released"
    );
}

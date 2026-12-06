#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::{MultiSchedulerPool, SimCluster};
use dreamvm_core_word::{AtomTable, RawWord};

const TIMEOUT: Duration = Duration::from_millis(200);

fn fixture_beam_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-support/fixtures")
        .join(name)
}

/// A `receive ... after T` on a pool promoted from a `SimCluster` waits `T`
/// from the moment it is armed, on every scheduler, however long the VM clock
/// has been running (`erts_set_proc_timer_term`, erl_hl_timer.c, counts from
/// `erts_get_monotonic_time`).
#[test]
fn first_receive_timeout_on_a_promoted_pool_waits_from_the_moment_it_is_armed() {
    let beam_bytes = std::fs::read(fixture_beam_path("promoted_timeout.beam"))
        .expect("read promoted_timeout.beam fixture");

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&beam_bytes, &atoms).unwrap());
    let cs = Arc::new(cs);

    // The VM clock must be further from its start than the timeout is long: a
    // timeout counted from the clock's start would then already have passed.
    dreamvm_core_heap::clock::advance_monotonic_past_ns(2 * TIMEOUT.as_nanos() as u64);

    let sim = SimCluster::with_code_and_atoms(2, 0x7131_2026, cs, Arc::clone(&atoms));
    let pool = MultiSchedulerPool::from_sim_cluster(sim, 4_000);
    // Successive unbound spawns land on successive schedulers.
    for scheduler in 1..=2_i64 {
        let armed_after = Instant::now();
        let root = pool.spawn_beam_mfa("promoted_timeout", "run", &[]);
        assert!(
            pool.wait_for_target_or_halt(root, Duration::from_secs(10)),
            "promoted_timeout:run/0 did not finish on scheduler {scheduler}"
        );
        let waited = armed_after.elapsed();
        let rec = pool.completed_record(root).expect("root completed");
        assert!(
            matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::small(scheduler)),
            "promoted_timeout:run/0 did not return scheduler {scheduler}: {rec:?}"
        );
        assert!(
            waited >= TIMEOUT,
            "receive after {TIMEOUT:?} returned after {waited:?} on scheduler {scheduler}"
        );
    }
}

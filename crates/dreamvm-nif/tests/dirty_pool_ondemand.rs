#![forbid(unsafe_code)]

//! Regression tests verifying on-demand `DirtyPool` thread creation (`0` threads
//! before the first dirty job, `1` worker on a single job rather than `16`).

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use dreamvm_core_bif::registry::fallback_ets_registry;
use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};
use dreamvm_core_bif::{BIF_RAW, BifRet, BifVal, CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_nif::typed_bif::{
    TypedDirtySchedule, in_flight_dirty_bif_count, register_dirty_bif_waker, run_dirty_job,
};

#[cfg(target_os = "linux")]
fn count_dirty_pool_threads() -> usize {
    let Ok(entries) = std::fs::read_dir("/proc/self/task") else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        if let Ok(comm) = std::fs::read_to_string(entry.path().join("comm"))
            && comm.trim().starts_with("dream-typed-dir")
        {
            count += 1;
        }
    }
    count
}

fn finish_identity<'call>(
    _env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    output: i64,
) -> BifRet<'call> {
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        RawWord::small(output),
    ))
}

#[cfg(target_os = "linux")]
#[test]
fn dirty_io_pool_spawns_zero_threads_before_first_job_and_one_on_first_job() {
    assert_eq!(
        count_dirty_pool_threads(),
        0,
        "no dream-typed-dir OS threads may exist before dirty work is actually submitted"
    );

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let resources = Arc::new(SharedColdResourceTable::new());
    let key = resources.table_id();
    let (woke_tx, woke_rx) = mpsc::channel();
    let woke_tx = Mutex::new(woke_tx);
    let _guard = register_dirty_bif_waker(
        key,
        Arc::clone(&atoms),
        Arc::clone(&resources),
        Arc::new(move |pid| {
            let _ = woke_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .send(pid);
            true
        }),
        Arc::default(),
    );

    assert_eq!(
        count_dirty_pool_threads(),
        0,
        "registering a dirty waker alone must spawn 0 worker threads"
    );

    let pid = RawWord::pid(101, 0);
    let mut region = RegionOwner::with_capacity(4096, 256);
    let (trapped, _) = region
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, pid, &atoms, fallback_ets_registry());
            env.meta.resources = &resources;
            let ret = run_dirty_job(
                &mut env,
                &[],
                TypedDirtySchedule::Io,
                || 99_i64,
                finish_identity,
            );
            let stash = take_pending_cold_outcome();
            ret.is_cold_outcome() && matches!(stash.as_deref(), Some(BifColdOutcome::Trap { .. }))
        })
        .expect("bif ctx");
    assert!(trapped);
    assert_eq!(woke_rx.recv_timeout(Duration::from_secs(5)), Ok(pid));

    let spawned = count_dirty_pool_threads();
    assert_eq!(
        spawned, 1,
        "a single dirty I/O job must spawn exactly 1 dream-typed-dir thread, not all 16 (got {spawned})"
    );
    dreamvm_nif::typed_bif::on_actor_exit_dirty_bif(key, pid);
    assert_eq!(in_flight_dirty_bif_count(key), 0);
}

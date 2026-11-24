//! Perf-3 regression tests for lazy secondary `dream-sched-1..N` OS worker threads in
//! `MultiSchedulerPool` and parallel `.beam` pre-lowering (`CodeServer::prewarm_beam_slices_parallel`).

#![forbid(unsafe_code)]

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::{DetachedTerm, ProcessPriority};
use dreamvm_core_code::CodeServer;
use dreamvm_core_exec::MultiSchedulerPool;
use dreamvm_core_word::{AtomTable, RawWord};

const PERF3_ERL: &str = r#"-module(perf3_probe).
-export([add_entry/0, idle_sys/0, second_entry/0]).

add_entry() ->
    20 + 22.

idle_sys() ->
    receive
        stop -> ok
    end.

second_entry() ->
    100 + 23.
"#;

fn compile_probe_beam(dir: &std::path::Path) -> Vec<u8> {
    std::fs::create_dir_all(dir).expect("mkdir");
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let erl_file = dir.join("perf3_probe.erl");
    std::fs::write(&erl_file, PERF3_ERL).expect("write erl");
    let status = Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(dir)
        .arg(&erl_file)
        .stdin(Stdio::null())
        .status()
        .expect("run erlc");
    assert!(status.success(), "erlc failed");
    std::fs::read(dir.join("perf3_probe.beam")).expect("read beam")
}

#[test]
fn multi_scheduler_pool_spawns_secondary_os_threads_lazily_and_consumes_prelowered_cache() {
    let tmp_dir = std::env::temp_dir().join(format!("dreamvm_perf3_probe_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let beam_bytes = compile_probe_beam(&tmp_dir);
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let cs = Arc::new(CodeServer::new());
    cs.prewarm_beam_slices_parallel(&atoms, &[beam_bytes.as_slice(), beam_bytes.as_slice()]);

    let pre = cs
        .take_prelowered_for_bytes(&beam_bytes, cs.load_options())
        .expect("prewarmed module must hit O(1) prelowered cache");

    let mut pool = MultiSchedulerPool::new(8, Arc::clone(&cs), Arc::clone(&atoms), 4_000);
    assert_eq!(pool.dir.num_schedulers(), 8);
    assert!(pool.dir.shards[0].is_worker_started());
    for s in &pool.dir.shards[1..] {
        assert!(
            !s.is_worker_started(),
            "secondary scheduler OS thread {} must stay unspawned until work arrives",
            s.sched_id
        );
    }

    pool.load_beam_module(pre, Duration::from_secs(5))
        .expect("load prelowered module");

    // System process stays on shard 0 while shallow, spawning zero secondary threads.
    let _sys = pool.spawn_system_beam_mfa("perf3_probe", "idle_sys", &[], ProcessPriority::High);
    for s in &pool.dir.shards[1..] {
        assert!(!s.is_worker_started());
    }

    // 1st regular round-robin spawn -> shard 0; 2nd regular round-robin spawn -> shard 1 (lazy start!).
    let p0 = pool.spawn_beam_mfa("perf3_probe", "add_entry", &[]);
    assert!(!pool.dir.shards[1].is_worker_started());

    let p1 = pool.spawn_beam_mfa("perf3_probe", "second_entry", &[]);
    assert!(
        pool.dir.shards[1].is_worker_started(),
        "routing work to shard 1 must lazily start dream-sched-1"
    );
    for s in &pool.dir.shards[2..] {
        assert!(
            !s.is_worker_started(),
            "shards 2..8 must remain unspawned when unused"
        );
    }

    assert!(pool.wait_for_target_or_halt(p0, Duration::from_secs(5)));
    assert!(pool.wait_for_target_or_halt(p1, Duration::from_secs(5)));
    let r0 = pool.completed_record(p0).expect("p0 completed");
    let r1 = pool.completed_record(p1).expect("p1 completed");
    let imm = |opt: Option<DetachedTerm>| match opt {
        Some(DetachedTerm::Immediate(w)) => Some(w),
        _ => None,
    };
    assert_eq!(imm(r0.normal_return), Some(RawWord::small(42)));
    assert_eq!(imm(r1.normal_return), Some(RawWord::small(123)));

    pool.shutdown_and_join();
}

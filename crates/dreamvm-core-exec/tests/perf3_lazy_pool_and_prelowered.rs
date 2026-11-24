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
-export([add_entry/0, idle_sys/0, second_entry/0, seq_port_entry/1, traced_sender/2]).

add_entry() ->
    20 + 22.

idle_sys() ->
    receive
        stop -> ok
    end.

second_entry() ->
    100 + 23.

traced_sender(Target, ReplyTo) ->
    erlang:seq_trace(label, 777),
    erlang:seq_trace(send, true),
    Target ! traced_first,
    ReplyTo ! sent_traced.

seq_port_entry(Port) ->
    Self = self(),
    spawn(perf3_probe, traced_sender, [Self, Self]),
    receive
        sent_traced -> ok
    end,
    %% At this point `traced_first` is sitting unread in `Self`'s mailbox while
    %% `*gates == 0` and `dir.seq_tokens_used() == true`. Calling `port_control`
    %% synchronously enqueues `port_immediate` via `drain_quiescent_in_turn_messages`.
    _ = erlang:port_control(Port, 1, <<>>),
    receive
        traced_first -> ok
    end,
    {label, 777} = erlang:seq_trace_info(label),
    receive
        port_immediate -> ok
    end,
    %% Receiving a port-originated message MUST preserve the active `seq_trace` token!
    {label, Lbl} = erlang:seq_trace_info(label),
    Lbl.
"#;

fn compile_probe_beam(dir: &std::path::Path) -> Vec<u8> {
    std::fs::create_dir_all(dir).expect("mkdir");
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover OTP");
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

struct ImmediatePortControlHooks {
    dir: std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>,
    reply_atom: u32,
}

impl dreamvm_core_actor::CoreSubsystemHooks for ImmediatePortControlHooks {
    fn port_control(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        _cmd: u32,
        _data: &[u8],
        _traces: &mut dyn dreamvm_core_actor::port_trace::PortTraceSink,
    ) -> Result<Vec<u8>, u32> {
        if let Some(dir) = self.dir.upgrade()
            && let Some((_, generation, _)) = caller_pid.as_pid()
            && let Some(slot) = dir.slot_for_pid(caller_pid)
        {
            let _ = slot.push_signal(
                generation,
                dreamvm_core_actor::SignalEnvelope::Message {
                    from: port,
                    payload: DetachedTerm::immediate(RawWord::atom(self.reply_atom)),
                },
            );
        }
        Ok(vec![1])
    }
}

#[test]
fn clear_prelowered_reclaims_unused_entries_and_in_turn_port_drain_preserves_seq_trace() {
    let tmp_dir =
        std::env::temp_dir().join(format!("dreamvm_perf3_seq_port_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let beam_bytes = compile_probe_beam(&tmp_dir);
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let cs = Arc::new(CodeServer::new());
    cs.prewarm_beam_slices_parallel(&atoms, &[beam_bytes.as_slice()]);
    assert_eq!(cs.prelowered_module_count(), 1);
    assert_eq!(cs.clear_prelowered_modules(), 1);
    assert_eq!(cs.prelowered_module_count(), 0);

    cs.prewarm_beam_slices_parallel(&atoms, &[beam_bytes.as_slice()]);
    let pre = cs
        .take_prelowered_for_bytes(&beam_bytes, cs.load_options())
        .expect("prelowered hit");
    assert_eq!(cs.prelowered_module_count(), 0);

    let mut pool = MultiSchedulerPool::new(2, Arc::clone(&cs), Arc::clone(&atoms), 4_000);
    let reply_atom = atoms.intern("port_immediate");
    pool.dir
        .set_subsystems(Some(Arc::new(ImmediatePortControlHooks {
            dir: Arc::downgrade(&pool.dir),
            reply_atom,
        })));
    pool.load_beam_module(pre, Duration::from_secs(5))
        .expect("load module");

    let port_w = RawWord::port(9, 0);
    let pid = pool.spawn_beam_mfa(
        "perf3_probe",
        "seq_port_entry",
        &[DetachedTerm::immediate(port_w)],
    );
    assert!(pool.wait_for_target_or_halt(pid, Duration::from_secs(5)));
    let rec = pool.completed_record(pid).expect("completed");
    assert!(matches!(
        rec.normal_return,
        Some(DetachedTerm::Immediate(w)) if w == RawWord::small(777)
    ));

    pool.shutdown_and_join();
}

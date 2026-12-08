#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::time::Duration;
#[cfg(not(unix))]
use std::time::Instant;

use dreamvm_core_actor::{DetachedTerm, FlightKind, gate_bits};
use dreamvm_core_bif::{
    BIF_RAW, BifRet, BifVal, CoreBifEnv, CoreBifRegistration, CoreBifRegistry, TARGET_NS_PER_RED,
    WARMUP_STAGE_WARMED,
};
use dreamvm_core_code::beam_loader::load_beam_module_with;
use dreamvm_core_exec::cluster::{ClusterFuelStep, SimCluster};
use dreamvm_core_word::{ATOM_OK, RawWord};
use dreamvm_test_toolchain::OtpOraclePool;

fn burn_cpu_micros(us: u64) {
    if us == 0 {
        return;
    }
    #[cfg(unix)]
    {
        let target_ns = us.saturating_mul(1_000);
        let t0 = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
        let start_ns = (t0.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(t0.tv_nsec as u64);
        let mut acc = 1u64;
        loop {
            for i in 0..256u64 {
                acc = core::hint::black_box(acc.wrapping_mul(6364136223846793005).wrapping_add(i));
            }
            let now = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
            let cur_ns = (now.tv_sec as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(now.tv_nsec as u64);
            if cur_ns.saturating_sub(start_ns) >= target_ns {
                break;
            }
        }
        let _ = core::hint::black_box(acc);
    }
    #[cfg(not(unix))]
    {
        let start = Instant::now();
        let target = Duration::from_micros(us);
        let mut acc = 1u64;
        while start.elapsed() < target {
            acc = core::hint::black_box(acc.wrapping_mul(6364136223846793005).wrapping_add(1));
        }
        let _ = core::hint::black_box(acc);
    }
}

fn cbif_cpu_burn_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let us = args.first().and_then(|v| v.as_small()).unwrap_or(0).max(0) as u64;
    let extra = args.get(1).and_then(|v| v.as_small()).unwrap_or(0).max(0) as u32;
    burn_cpu_micros(us);
    if extra > 0 {
        env.ctx.charge_work(extra);
    }
    BifRet::ok(BifVal::atom(BIF_RAW, ATOM_OK))
}

fn detached_small(d: &DetachedTerm) -> Option<i64> {
    let mut scratch = dreamvm_core_heap::RegionOwner::with_capacity(8, 0);
    d.materialize_into(&mut scratch).as_small()
}

fn register_probe_bif(function: &'static str, arity: u32, dylib_gen: u32) -> usize {
    let reg = CoreBifRegistration {
        module: "adaptive_probe",
        function,
        arity,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_cpu_burn_2,
        reentrant: None,
        native_impl: "dreamvm-core-exec::adaptive_test",
        origin: "test",
    };
    CoreBifRegistry::upsert_dev_bif(&reg, "adaptive_probe", dylib_gen)
        .expect("register adaptive_probe BIF")
}

fn enable_real_clock(cluster: &mut SimCluster) {
    cluster.dir.enable_real_time_clock();
    if let Some(origin) = cluster.dir.real_time_origin() {
        for shard in &mut cluster.shards {
            shard.timer_wheel.set_origin(origin);
        }
    }
}

fn compile_and_load(cluster: &mut SimCluster, erl_src: &str) {
    cluster.code_server.set_dev_reload_enabled(true);
    let pool = OtpOraclePool::global().expect("pinned C-BEAM oracle must be available");
    let compiled = pool
        .compile_erl(erl_src, Duration::from_secs(5))
        .expect("compile inline Erlang fixture");
    let module = load_beam_module_with(
        &compiled.bytes,
        &cluster.atoms,
        cluster.code_server.load_options(),
    )
    .expect("load compiled .beam fixture");
    cluster
        .load_beam_module(module, 4_000, 256)
        .expect("commit module into CodeServer");
}

#[test]
fn real_driver_cold_start_calibrates_and_yields_cooperatively_on_s1() {
    let slot = register_probe_bif("s1_spin", 2, 1);
    CoreBifRegistry::reset_slot_adaptive_state(slot);

    let erl_src = r#"
-module(adaptive_s1_suite).
-export([entry/0, burner/2, observer/2]).

entry() ->
    Self = self(),
    Obs = spawn(adaptive_s1_suite, observer, [Self, 0]),
    %% 400 calls < 4,000 reductions: without adaptive calibration, all 400 calls would run
    %% inside a single +S1 turn before `observer` could advance!
    Burn = spawn(adaptive_s1_suite, burner, [Obs, 400]),
    receive
        {done, Burn, ObsTicks} -> ObsTicks
    end.

burner(Obs, 0) ->
    Obs ! {stop, self()};
burner(Obs, N) ->
    ok = adaptive_probe:s1_spin(15, 0),
    burner(Obs, N - 1).

observer(Parent, Ticks) ->
    receive
        {stop, Burn} ->
            Parent ! {done, Burn, Ticks}
    after 0 ->
        erlang:yield(),
        observer(Parent, Ticks + 1)
    end.
"#;

    let mut cluster = SimCluster::new(1, 0xA11C_E001);
    enable_real_clock(&mut cluster);
    compile_and_load(&mut cluster, erl_src);

    let entry_pid = cluster.spawn_beam_mfa("adaptive_s1_suite", "entry", &[]);
    cluster.set_target_actor(Some(entry_pid));
    cluster.run_until_quiescent(4_000, 10_000);

    let rec = cluster
        .take_completed_record(entry_pid)
        .expect("entry process must complete");
    let obs_ticks = rec
        .normal_return
        .as_ref()
        .and_then(detached_small)
        .expect("entry returns integer observer tick count");

    let stats = CoreBifRegistry::adaptive_stats(slot).expect("slot stats present");
    assert_eq!(
        stats.warmup_stage, WARMUP_STAGE_WARMED,
        "300 calls must complete exponential cold-start warmup to stage 8: {stats:?}"
    );
    assert!(
        stats.base_cost >= 30,
        "15 us (~100 reds) CPU spin must calibrate base_cost >> 1, got {stats:?}"
    );
    assert!(
        obs_ticks >= 3,
        "300 calls to a ~20 us BIF must preempt across multiple +S1 slices instead of running all 300 in 1 turn (obs_ticks={obs_ticks}, stats={stats:?})"
    );
}

#[test]
fn sim_driver_is_bit_exact_across_calibrated_slots_and_host_jitter() {
    let slot = register_probe_bif("sim_spin", 2, 1);
    CoreBifRegistry::reset_slot_adaptive_state(slot);

    let erl_src = r#"
-module(adaptive_sim_suite).
-export([run/2, worker/4]).

run(SpinUs, ExtraReds) ->
    Self = self(),
    W1 = spawn(adaptive_sim_suite, worker, [Self, 1, SpinUs, ExtraReds]),
    W2 = spawn(adaptive_sim_suite, worker, [Self, 2, SpinUs, ExtraReds]),
    collect(W1, W2, 0, []).

worker(Parent, Tag, SpinUs, ExtraReds) ->
    loop(Parent, Tag, SpinUs, ExtraReds, 40).

loop(Parent, Tag, _SpinUs, _ExtraReds, 0) ->
    Parent ! {done, Tag};
loop(Parent, Tag, SpinUs, ExtraReds, N) ->
    ok = adaptive_probe:sim_spin(SpinUs, ExtraReds),
    Parent ! {step, Tag, N},
    loop(Parent, Tag, SpinUs, ExtraReds, N - 1).

collect(_W1, _W2, 2, Acc) ->
    erlang:phash2(lists:reverse(Acc, []));
collect(W1, W2, DoneCount, Acc) ->
    receive
        {done, W} ->
            collect(W1, W2, DoneCount + 1, [{done, W} | Acc]);
        Msg ->
            collect(W1, W2, DoneCount, [Msg | Acc])
    end.
"#;

    // 1. Run baseline virtual-clock simulation BEFORE slot calibration (`SpinUs = 0`).
    let mut sim_cold = SimCluster::new(2, 0x51A7_CE29);
    sim_cold.set_default_gates(gate_bits::FLIGHT_RING);
    compile_and_load(&mut sim_cold, erl_src);
    let p1 = sim_cold.spawn_beam_mfa(
        "adaptive_sim_suite",
        "run",
        &[
            DetachedTerm::immediate(RawWord::small(0)),
            DetachedTerm::immediate(RawWord::small(7)),
        ],
    );
    sim_cold.set_target_actor(Some(p1));
    let turns_1 = sim_cold.run_until_quiescent(200, 10_000);
    let reds_1 = sim_cold.total_reductions();
    let hash_1 = sim_cold
        .take_completed_record(p1)
        .and_then(|r| r.normal_return)
        .and_then(|d| detached_small(&d))
        .expect("sim_cold result");

    // 2. Warm the exact same BIF slot on `RealDriver` so `base_cost` rises well above 1!
    {
        let mut real_cluster = SimCluster::new(1, 0x99);
        enable_real_clock(&mut real_cluster);
        compile_and_load(&mut real_cluster, erl_src);
        let pr = real_cluster.spawn_beam_mfa(
            "adaptive_sim_suite",
            "run",
            &[
                DetachedTerm::immediate(RawWord::small(30)),
                DetachedTerm::immediate(RawWord::small(0)),
            ],
        );
        real_cluster.set_target_actor(Some(pr));
        real_cluster.run_until_quiescent(4_000, 10_000);
    }
    let warmed = CoreBifRegistry::adaptive_stats(slot).expect("warmed stats");
    assert!(
        warmed.base_cost > 40,
        "expected RealDriver calibration > 40: {warmed:?}"
    );

    // 3. Re-run virtual-clock `SimCluster` with actual `20 us` host CPU burn AND the warmed slot!
    let mut sim_warm = SimCluster::new(2, 0x51A7_CE29);
    sim_warm.set_default_gates(gate_bits::FLIGHT_RING);
    compile_and_load(&mut sim_warm, erl_src);
    let p2 = sim_warm.spawn_beam_mfa(
        "adaptive_sim_suite",
        "run",
        &[
            DetachedTerm::immediate(RawWord::small(20)),
            DetachedTerm::immediate(RawWord::small(7)),
        ],
    );
    sim_warm.set_target_actor(Some(p2));
    let turns_2 = sim_warm.run_until_quiescent(200, 10_000);
    let reds_2 = sim_warm.total_reductions();
    let hash_2 = sim_warm
        .take_completed_record(p2)
        .and_then(|r| r.normal_return)
        .and_then(|d| detached_small(&d))
        .expect("sim_warm result");

    assert_eq!(
        turns_1, turns_2,
        "SimCluster turn count must be bit-identical"
    );
    assert_eq!(
        reds_1, reds_2,
        "SimCluster total_reductions must ignore RealDriver slot calibration and host CPU time"
    );
    assert_eq!(
        hash_1, hash_2,
        "SimCluster message arrival schedule must be bit-for-bit identical"
    );
}

#[test]
fn slice_overrun_emits_flight_event_long_schedule_and_hysteresis_warnings() {
    let bif_slot = register_probe_bif("overrun_bif", 2, 0);
    let nif_slot = register_probe_bif("overrun_nif", 2, 1);
    CoreBifRegistry::mark_slot_rustler_nif(nif_slot, true);

    let erl_src = r#"
-module(adaptive_overrun_suite).
-export([monitor_entry/0, single_overrun_worker/1, warmup_and_warn/0]).

monitor_entry() ->
    _Old = erts_internal:system_monitor(legacy, self(), [{long_schedule, 1}]),
    Worker = spawn(adaptive_overrun_suite, single_overrun_worker, [self()]),
    Worker ! go,
    receive
        {monitor, Worker, long_schedule, Info} when is_list(Info) ->
            Worker ! finish,
            receive
                {worker_done, Worker} -> ok
            end
    end.

single_overrun_worker(Parent) ->
    receive
        go ->
            %% 2,600 us > 2,000 us SLICE_OVERRUN_THRESHOLD_NS!
            ok = adaptive_probe:overrun_bif(2600, 0),
            receive
                finish -> Parent ! {worker_done, self()}
            end
    end.

warmup_and_warn() ->
    %% Advance warmup_stage to 8 across 600 fast calls (> 383 worst-case warmup period sum),
    %% then trigger 4 > 2.4 ms turns so overrun_count >= 3 and ewma_cpu_us >= 1,000!
    fast_warm_bif(600),
    fast_warm_nif(600),
    overrun_turns_bif(4),
    overrun_turns_nif(4),
    ok.

fast_warm_bif(0) -> ok;
fast_warm_bif(N) ->
    ok = adaptive_probe:overrun_bif(0, 0),
    fast_warm_bif(N - 1).

fast_warm_nif(0) -> ok;
fast_warm_nif(N) ->
    ok = adaptive_probe:overrun_nif(0, 0),
    fast_warm_nif(N - 1).

overrun_turns_bif(0) -> ok;
overrun_turns_bif(N) ->
    ok = adaptive_probe:overrun_bif(2500, 4000),
    overrun_turns_bif(N - 1).

overrun_turns_nif(0) -> ok;
overrun_turns_nif(N) ->
    ok = adaptive_probe:overrun_nif(2500, 4000),
    overrun_turns_nif(N - 1).
"#;

    let mut cluster = SimCluster::new(1, 0x0FE2_2001);
    enable_real_clock(&mut cluster);
    compile_and_load(&mut cluster, erl_src);

    let mon_pid = cluster.spawn_beam_mfa("adaptive_overrun_suite", "monitor_entry", &[]);
    cluster.set_target_actor(Some(mon_pid));
    cluster.run_until_quiescent(4_000, 5_000);

    let mon_rec = cluster
        .take_completed_record(mon_pid)
        .expect("monitor_entry must receive {monitor, Worker, long_schedule, Info} and finish");
    assert_eq!(
        mon_rec.normal_return.as_ref().and_then(|d| d.as_atom()),
        Some(ATOM_OK)
    );

    let events = cluster.flight_ring.snapshot();
    let overrun_events: Vec<_> = events
        .iter()
        .filter(|e| e.kind == FlightKind::SliceOverrun)
        .collect();
    assert!(
        !overrun_events.is_empty(),
        "expected FlightKind::SliceOverrun in FlightRing, got events={events:?}"
    );
    assert!(
        overrun_events.iter().any(|e| e.peer_or_aux >= 2_000),
        "SliceOverrun aux payload must record elapsed microseconds >= 2,000: {overrun_events:?}"
    );

    CoreBifRegistry::reset_slot_adaptive_state(bif_slot);
    CoreBifRegistry::reset_slot_adaptive_state(nif_slot);
    let warn_pid = cluster.spawn_beam_mfa("adaptive_overrun_suite", "warmup_and_warn", &[]);
    cluster.set_target_actor(Some(warn_pid));
    cluster.run_until_quiescent(4_000, 10_000);
    let warn_rec = cluster
        .take_completed_record(warn_pid)
        .expect("warmup_and_warn must complete");
    assert_eq!(
        warn_rec.normal_return.as_ref().and_then(|d| d.as_atom()),
        Some(ATOM_OK)
    );

    let bif_stats = CoreBifRegistry::adaptive_stats(bif_slot).expect("bif stats");
    let nif_stats = CoreBifRegistry::adaptive_stats(nif_slot).expect("nif stats");
    assert_eq!(bif_stats.warmup_stage, WARMUP_STAGE_WARMED);
    assert!(
        bif_stats.overrun_count >= 3,
        "expected >= 3 overruns: {bif_stats:?}"
    );
    assert!(
        bif_stats.ewma_cpu_us >= 1_000,
        "expected ewma >= 1000 us: {bif_stats:?}"
    );
    assert!(
        bif_stats.fairness_warnings >= 1,
        "expected hysteresis fairness warning on #bif slot: {bif_stats:?}"
    );
    assert_eq!(
        nif_stats.fairness_warnings, 1,
        "dev-reload dylib_gen=1 #rustler::nif slot must latch exactly 1 warning per generation: {nif_stats:?}"
    );
}

#[test]
fn slice_overrun_never_bills_the_unspent_slice() {
    let slot = register_probe_bif("overrun_billing", 2, 0);
    CoreBifRegistry::reset_slot_adaptive_state(slot);

    let erl_src = r#"
-module(adaptive_overrun_billing_suite).
-export([entry/0]).

entry() ->
    %% Calibrate the probe as a fast call, so one slow call bills its learned cost.
    warm(600),
    {reductions, Before} = process_info(self(), reductions),
    %% 2,500 us > 2,000 us SLICE_OVERRUN_THRESHOLD_NS, then wait with reductions left.
    ok = adaptive_probe:overrun_billing(2500, 0),
    receive after 1 -> ok end,
    {reductions, After} = process_info(self(), reductions),
    After - Before.

warm(0) -> ok;
warm(N) ->
    ok = adaptive_probe:overrun_billing(0, 0),
    warm(N - 1).
"#;

    let mut cluster = SimCluster::new(1, 0x0FE2_2002);
    enable_real_clock(&mut cluster);
    compile_and_load(&mut cluster, erl_src);

    let pid = cluster.spawn_beam_mfa("adaptive_overrun_billing_suite", "entry", &[]);
    cluster.set_target_actor(Some(pid));
    cluster.run_until_quiescent(4_000, 1_000);

    let rec = cluster
        .take_completed_record(pid)
        .expect("entry process must complete");
    let spent = rec
        .normal_return
        .as_ref()
        .and_then(detached_small)
        .expect("entry returns its reduction delta");
    assert!(
        cluster
            .flight_ring
            .snapshot()
            .iter()
            .any(|e| e.kind == FlightKind::SliceOverrun),
        "the slow turn must still be reported as a slice overrun"
    );
    assert!(
        spent < 100,
        "an overrunning turn must bill only the work it did, not its unspent slice: {spent}"
    );
}

#[test]
fn sandboxed_isolate_real_clock_clamps_fuel_to_elapsed_turn_time() {
    let slot = register_probe_bif("fuel_amp", 2, 1);

    let erl_src = r#"
-module(adaptive_fuel_suite).
-export([amplify/0]).

amplify() ->
    %% Turn 1 burns 3,000 us (~20,000 CPU-equiv reductions) and yields at < 4,000 bytecode reds!
    ok = adaptive_probe:fuel_amp(3000, 0),
    erlang:yield(),
    done.
"#;

    CoreBifRegistry::reset_slot_adaptive_state(slot);
    let mut cluster = SimCluster::new(1, 0xF0E1_7777);
    enable_real_clock(&mut cluster);
    compile_and_load(&mut cluster, erl_src);

    let pid = cluster.spawn_beam_mfa("adaptive_fuel_suite", "amplify", &[]);
    cluster.set_target_actor(Some(pid));

    // Budget = 5,000 reductions. Without `turn_elapsed_ns / TARGET_NS_PER_RED` clamping, Turn 1
    // bills <= 4,000 reductions and Turn 2 would run and return `TargetCompleted` (`done`).
    // With CPU-time clamping, Turn 1 deducts >= 20,000 fuel reductions and preempts immediately!
    let step = cluster.run_with_fuel_and_quota(5_000, None);
    let expected_min_reds = 2_500_000 / TARGET_NS_PER_RED;
    match step {
        ClusterFuelStep::FuelExhausted { consumed_reds } => {
            assert!(
                consumed_reds >= expected_min_reds,
                "expected CPU-time clamped fuel >= {expected_min_reds}, got {consumed_reds}"
            );
            assert!(
                cluster.completed_record(pid).is_none(),
                "actor must be preempted before Turn 2 completes"
            );
        }
        other => panic!(
            "expected FuelExhausted on 3 ms BIF under 5,000-red isolate budget, got {other:?}"
        ),
    }
}

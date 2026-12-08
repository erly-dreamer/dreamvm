//! A foreign trace-info readback settles its stored completion before the
//! liveness fallback.
//!
//! `erlang:trace_info(Pid, flags)` on another process parks and re-enters its
//! BIF: the target answers between its turns and the detached reply waits in
//! the caller's shared slot. When the target exits after answering (the stop
//! and the readback request arrive in one causal order), the caller's
//! re-entry must return the stored answer, exactly as the pinned OTP does,
//! and leave the shared slot empty for the next request. Returning the
//! liveness fallback instead would publish `undefined` for an in-flight
//! answer and strand the stored reply for whichever request reads the slot
//! next.

#![forbid(unsafe_code)]
#![allow(missing_docs)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_test_toolchain::output_bounded;

const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");

const PROBE_SRC: &str = r#"-module(sim_foreign_trace_readback).
-export([run_live/0, run_exit_after_reply/0]).

%% Live-target control run on stock OTP (where racing `Target ! stop` against
%% `erlang:trace_info/2` on OS threads can admit the exit before the readback).
run_live() ->
    Self = self(),
    Target = spawn(fun() ->
        Self ! {ready, self()},
        target()
    end),
    receive {ready, Target} -> ok end,
    Res = erlang:trace_info(Target, flags),
    Target ! stop,
    Res.

%% Deterministic exit-after-reply sequence run on DREAM's single-scheduler
%% simulator so `Target` answers the readback and exits before the caller's
%% re-entry settles the stored reply.
run_exit_after_reply() ->
    Target = spawn(fun target/0),
    erlang:yield(),
    Target ! stop,
    erlang:trace_info(Target, flags).

target() ->
    receive
        stop -> ok
    after 1000 ->
        ok
    end.
"#;

fn scratch() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "dreamvm_foreign_trace_readback_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn compile(dir: &Path, src: &str, module: &str) {
    let erl_path = dir.join(format!("{module}.erl"));
    std::fs::write(&erl_path, src).unwrap();
    let output = output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .args(["exec", "--", "erlc", "+deterministic"])
            .arg("-o")
            .arg(dir)
            .arg(&erl_path)
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(3),
    );
    assert!(output.status.success(), "{output:?}");
}

fn otp(dir: &Path, eval: &str) -> String {
    let output = output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args([
                "exec",
                "--",
                "bash",
                "-c",
                "cd \"$1\" && exec erl +S 2 -noshell -pa . -eval \"$2\"",
                "erl",
            ])
            .arg(dir)
            .arg(eval),
        Duration::from_secs(20),
    );
    assert!(
        output.status.success(),
        "the pinned OTP oracle must run the probe: {output:?}"
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn foreign_trace_info_settles_the_stored_answer_before_liveness() {
    let dir = scratch();
    compile(&dir, PROBE_SRC, "sim_foreign_trace_readback");
    let bytes = std::fs::read(dir.join("sim_foreign_trace_readback.beam")).unwrap();

    let oracle = otp(
        &dir,
        "io:format(\"~p~n\", [sim_foreign_trace_readback:run_live()]), halt(0).",
    );
    assert_eq!(
        oracle, "{flags,[]}",
        "the pinned OTP oracle delivers the live-target answer"
    );

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim = SimCluster::with_code_and_atoms(
        1,
        42,
        Arc::new(dreamvm_core_code::CodeServer::new()),
        Arc::clone(&atoms),
    );
    let module = load_beam_module(&bytes, &atoms).unwrap();
    sim.load_beam_module(module, 4000, 400_000).unwrap();

    let pid = sim.spawn_beam_mfa("sim_foreign_trace_readback", "run_exit_after_reply", &[]);
    sim.run_until_quiescent(4000, 400_000);

    let record = sim.completed_record(pid).expect("the probe must finish");
    let mut tmp_owner = dreamvm_core_heap::RegionOwner::with_capacity(64, 8);
    let result_w = record
        .normal_return
        .as_ref()
        .unwrap_or_else(|| panic!("the probe must return normally: {:?}", record.exit_reason))
        .materialize_into(&mut tmp_owner);
    let rendered = tmp_owner
        .with_turn_read(result_w, |read, _| {
            dreamvm_core_heap::term_printer::render_term(
                read,
                &atoms,
                None,
                result_w,
                i64::MAX,
                None,
            )
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
        })
        .flatten()
        .unwrap_or_default();
    assert_eq!(
        rendered, "{flags,[]}",
        "the stored answer must settle before the liveness fallback"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

const CUSTOM_TRACER_PROBE_SRC: &str = r#"-module(sim_custom_tracer_readback).
-export([run/0]).

run() ->
    State = {state_tag, fill(32)},
    MS = [{['_'], [], [{return_trace}]}],
    MetaMS = [{['_'], [], [{message, {const, State}}]}],
    _ = erlang:trace_pattern(on_load, MS, [local]),
    _ = erlang:trace_pattern(on_load, MetaMS, [{meta, sim_custom_tracer, State}]),
    {meta, {sim_custom_tracer, State}} = erlang:trace_info(on_load, meta),
    ok = check_on_load_all(300, State, MS, MetaMS),

    _ = erlang:trace(new_processes, true, [call, {tracer, sim_custom_tracer, State}]),
    {tracer, {sim_custom_tracer, State}} = erlang:trace_info(new_processes, tracer),

    _ = erlang:trace(new_ports, true, [ports, {tracer, sim_custom_tracer, State}]),
    {tracer, {sim_custom_tracer, State}} = erlang:trace_info(new_ports, tracer),

    %% `trace` budget readback: single items, `all`, and invalid item rejection.
    {dropped, 0} = erlang:trace_info(trace, dropped),
    {max_queue, infinity} = erlang:trace_info(trace, max_queue),
    {all, TraceAll} = erlang:trace_info(trace, all),
    0 = lookup(dropped, TraceAll),
    infinity = lookup(max_queue, TraceAll),
    badarg = try erlang:trace_info(trace, bogus_item) catch error:R -> R end,
    ok.

check_on_load_all(0, _, _, _) -> ok;
check_on_load_all(N, State, MS, MetaMS) ->
    %% Pressure the nursery before each `on_load` `all` readback so `match_spec`,
    %% `meta_match_spec`, and `meta` allocations cross minor collections.
    _ = fill(24),
    {all, Rows} = erlang:trace_info(on_load, all),
    local = lookup(traced, Rows),
    MS = lookup(match_spec, Rows),
    {sim_custom_tracer, State} = lookup(meta, Rows),
    MetaMS = lookup(meta_match_spec, Rows),
    check_on_load_all(N - 1, State, MS, MetaMS).

lookup(Key, [{Key, Val} | _]) -> Val;
lookup(Key, [_ | Rest]) -> lookup(Key, Rest).

fill(0) -> [];
fill(N) -> [N | fill(N - 1)].
"#;

fn test_tracer_enabled<'ctx, 'call, 'vm>(
    env: &mut dreamvm_core_bif::CoreBifEnv<'ctx, 'call, 'vm>,
    _args: &[dreamvm_core_bif::BifVal<'call>],
) -> dreamvm_core_bif::BifRet<'call> {
    dreamvm_core_bif::BifRet::ok(
        env.ctx
            .brand_raw(RawWord::atom(env.meta.atoms.intern("trace"))),
    )
}

fn test_tracer_trace<'ctx, 'call, 'vm>(
    env: &mut dreamvm_core_bif::CoreBifEnv<'ctx, 'call, 'vm>,
    _args: &[dreamvm_core_bif::BifVal<'call>],
) -> dreamvm_core_bif::BifRet<'call> {
    dreamvm_core_bif::BifRet::ok(
        env.ctx
            .brand_raw(RawWord::atom(env.meta.atoms.intern("ok"))),
    )
}

fn register_custom_tracer_nifs() {
    use dreamvm_core_bif::registry::{CoreBifRegistration, CoreBifRegistry};
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let enabled = CoreBifRegistration {
            module: "sim_custom_tracer",
            function: "enabled",
            arity: 3,
            base_cost: 1,
            capability: None,
            is_public: true,
            wants_process: false,
            func: test_tracer_enabled,
            reentrant: None,
            native_impl: "dreamvm-core-exec::test",
            origin: "test",
        };
        let trace = CoreBifRegistration {
            module: "sim_custom_tracer",
            function: "trace",
            arity: 5,
            base_cost: 1,
            capability: None,
            is_public: true,
            wants_process: false,
            func: test_tracer_trace,
            reentrant: None,
            native_impl: "dreamvm-core-exec::test",
            origin: "test",
        };
        CoreBifRegistry::upsert_dev_bif(&enabled, "sim_custom_tracer", 1).unwrap();
        CoreBifRegistry::upsert_dev_bif(&trace, "sim_custom_tracer", 1).unwrap();
    });
}

const CUSTOM_TRACER_MOD_SRC: &str = r#"-module(sim_custom_tracer).
-export([enabled/3, trace/5]).

enabled(_, _, _) -> trace.
trace(_, _, _, _, _) -> ok.
"#;

#[test]
fn custom_module_tracer_readback_across_on_load_new_processes_and_new_ports() {
    register_custom_tracer_nifs();
    let dir = scratch();
    compile(&dir, CUSTOM_TRACER_MOD_SRC, "sim_custom_tracer");
    compile(&dir, CUSTOM_TRACER_PROBE_SRC, "sim_custom_tracer_readback");
    let tracer_bytes = std::fs::read(dir.join("sim_custom_tracer.beam")).unwrap();
    let bytes = std::fs::read(dir.join("sim_custom_tracer_readback.beam")).unwrap();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim = SimCluster::with_code_and_atoms(
        1,
        42,
        Arc::new(dreamvm_core_code::CodeServer::new()),
        Arc::clone(&atoms),
    );
    sim.code_server.set_dev_reload_enabled(true);
    let tracer_mod = load_beam_module(&tracer_bytes, &atoms).unwrap();
    sim.load_beam_module(tracer_mod, 4000, 400_000).unwrap();
    let module = load_beam_module(&bytes, &atoms).unwrap();
    sim.load_beam_module(module, 4000, 400_000).unwrap();

    let pid = sim.spawn_beam_mfa("sim_custom_tracer_readback", "run", &[]);
    sim.run_until_quiescent(4000, 2_000_000);

    let record = sim.completed_record(pid).expect("the probe must finish");
    let ok_w = RawWord::atom(atoms.intern("ok"));
    if !matches!(record.normal_return, Some(dreamvm_core_actor::DetachedTerm::Immediate(w)) if w == ok_w)
    {
        let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(256, 16);
        let rw = record.exit_reason.materialize_into(&mut tmp);
        let rendered = tmp
            .with_turn_read(rw, |read, _| {
                dreamvm_core_heap::term_printer::render_term(read, &atoms, None, rw, i64::MAX, None)
                    .ok()
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
            })
            .flatten()
            .unwrap_or_default();
        panic!("custom module tracer readback failed: {rendered} ({record:?})");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

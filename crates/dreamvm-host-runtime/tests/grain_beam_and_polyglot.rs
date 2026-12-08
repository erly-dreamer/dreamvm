//! BEAM grain qualification suite:
//! - BEAM `-behaviour(dreamvm_grain)` and Elixir `DreamVM.Grain` (`0` `tokio` required on `beam-core + grains`;
//!   the Tokio-free witness is the run built with `--no-default-features --features beam-core,grains`,
//!   under which the gate admits no Tokio; under default features the same cases run with Tokio linked)
//! - `SandboxSurface::PureScript` isolation (`dreamvm_grain:*` rejected with `ScriptEvalError::Undef`)
//! - Real BEAM `Actor` identity (`Pid`, `process_info`, `monitor`, reductions) & `StatelessWorker` pools
//! - `state_rev: u64` lost-update guard across `call_chain` and `interleave` (`put_state/1`, `state/0`,
//!   `{call_and_continue, ...}`, and `{error, {reentrant_state_conflict, StartRev, CurrentRev}}`)
//! - `DurabilityMode::Journal` `EffectCompletion` crash replay (`effect/2` + outbound `call/2,3`),
//!   mid-turn `persist/0,1`, `journal_filter => calls_and_reminders_only`, and `RequestId` deduplication
//! - `DREAM_GRAIN_SNAP_V1` dual-lane `[RawWord]` fast-lane vs portable ETF fallback & corrupt-snapshot safety
//! - Rolling `schema => 1 -> 2` `upcast/2` + `upcast_entry/2` + background `dreamvm_grain:rewrite/1`,
//!   durable `ReminderId` (`one_shot` & `repeating`) + `cancel_reminder/1`, and `1,050`-grain storm
//! - Multi-node polyglot `VmCluster` (`Rust <-> Elixir/Erlang` `CallChain` reentrancy + crash replay,
//!   live `TeleportOnly` `drain/1` migration, `Consistency` `lease_ttl` vs `Availability` `merge/3`,
//!   zombie `StaleEpoch` kill without `passivate/1`, and rapid same-name `(NodeName, creation)` restart).

#![cfg(all(feature = "beam-core", feature = "grains"))]
#![forbid(unsafe_code)]
#![allow(missing_docs)]

mod grain_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_host_runtime::NoMessage;
use dreamvm_host_runtime::core_vm::{CodePath, ExecOutcome, VmIsolate, VmIsolateConfig};
use dreamvm_host_runtime::grain_host::{
    DurabilityMode, GrainError, GrainHost, GrainKey, GrainOptions, InMemoryGrainStore,
    SnapshotPayloadKind, SnapshotRecord, SyncGrainCtx, SyncGrainSpec,
};
use dreamvm_host_runtime::script_sandbox::{ScriptEvalError, ScriptSandboxBuilder};
use dreamvm_nif::core_codec::OwnedTerm;
use dreamvm_test_toolchain::{ElixirInstallation, OtpInstallation, output_bounded};
use erly_etf::Term;
use erly_symbols::Atom;

const DREAMVM_GRAIN_MODULE_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_grain.beam");
const ELIXIR_DREAMVM_GRAIN_BEAM: &[u8] = include_bytes!("../fixtures/Elixir.DreamVM.Grain.beam");

fn compile_erl_batch(dir: &Path, sources: &[(&str, &str)]) -> PathBuf {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let ebin = dir.join("ebin");
    fs::create_dir_all(&ebin).expect("create ebin");
    fs::write(ebin.join("dreamvm_grain.beam"), DREAMVM_GRAIN_MODULE_BEAM)
        .expect("write dreamvm_grain.beam");
    fs::write(
        ebin.join("Elixir.DreamVM.Grain.beam"),
        ELIXIR_DREAMVM_GRAIN_BEAM,
    )
    .expect("write Elixir.DreamVM.Grain.beam");

    let mut erl_paths = Vec::with_capacity(sources.len());
    for (name, src) in sources {
        let p = dir.join(format!("{name}.erl"));
        fs::write(&p, src).expect("write .erl");
        erl_paths.push(p);
    }

    let mut cmd = Command::new(&erlc);
    cmd.arg("+debug_info")
        .arg("-pa")
        .arg(&ebin)
        .arg("-o")
        .arg(&ebin);
    for p in &erl_paths {
        cmd.arg(p);
    }
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "erlc failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    ebin
}

fn compile_elixir_file(dir: &Path, ebin: &Path, name: &str, src: &str) -> ElixirInstallation {
    let elixir = match ElixirInstallation::discover() {
        Ok(inst) => inst,
        Err(err) => panic!("pinned Elixir installation required: {err}"),
    };
    let ex_path = dir.join(format!("{name}.ex"));
    fs::write(&ex_path, src).expect("write .ex");
    let bin_name = if cfg!(windows) {
        "elixirc.bat"
    } else {
        "elixirc"
    };
    let elixirc = elixir.executable(bin_name).expect("elixirc executable");
    let mut cmd = Command::new(&elixirc);
    cmd.arg("--ignore-module-conflict")
        .arg("-pa")
        .arg(ebin)
        .arg("-o")
        .arg(ebin)
        .arg(&ex_path);
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "elixirc failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    elixir
}

fn new_core_vm_with_ebin(ebin: &Path, elixir_opt: Option<&ElixirInstallation>) -> VmIsolate {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let mut dirs = otp.ebin_dirs().expect("OTP ebin dirs");
    if let Some(elx) = elixir_opt {
        let elx_ebin = elx.root().join("lib").join("elixir").join("ebin");
        if elx_ebin.is_dir() {
            dirs.push(elx_ebin);
        }
    }
    dirs.push(ebin.to_path_buf());

    let mut vm = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 2,
        multi_threaded: true,
        ..VmIsolateConfig::default()
    });
    vm.enable_real_time_clock();
    vm.configure_code_path(CodePath::from_dirs(dirs));
    vm.preload_boot_support_modules()
        .expect("preload boot support modules");
    for entry in fs::read_dir(ebin).expect("read ebin") {
        let entry = entry.expect("dir entry");
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) == Some("beam") {
            let fname = p.file_name().unwrap().to_string_lossy();
            if fname != "dreamvm_grain.beam" && fname != "Elixir.DreamVM.Grain.beam" {
                vm.load_file(&p).expect("load compiled .beam");
            }
        }
    }
    vm
}

fn assert_eval_ok(vm: &mut VmIsolate, module: &str, func: &str) {
    match vm
        .run_scheduled_etf(module, func, &[])
        .unwrap_or_else(|e| panic!("{module}:{func}/0 VM error: {e}"))
    {
        ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok" => {}
        other => panic!("expected ok from {module}:{func}/0, got {other:?}"),
    }
}

// ============================================================================
// 1. Tokio-Free `beam-core + grains` Execution, Elixir `DreamVM.Grain`,
//    `SyncGrainSpec` Interop, Real `Actor` `Pid`, & `PureScript` Sandbox Gate
// ============================================================================

struct SyncPricingGrain;

impl SyncGrainSpec for SyncPricingGrain {
    const GRAIN_TYPE: &'static str = "sync_pricing_grain";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = i64;

    fn initial_state(_key: &String) -> i64 {
        100
    }

    fn handle_call(qty: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        let unit = ctx.state(|s| *s);
        Ok(unit * qty)
    }

    fn handle_cast(new_unit: i64, ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        ctx.update(|s| *s = new_unit);
        ctx.persist()?;
        Ok(())
    }
}

#[test]
fn beam_core_tokio_free_grains_sync_rust_interop_and_pure_script_sandbox() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let sandbox_probe_erl = r#"
-module(sandbox_grain_probe).
-export([try_grain_info/0]).
try_grain_info() ->
    dreamvm_grain:info().
"#;

    let cart_erl = r#"
-module(core_cart_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_cast/2, passivate/1]).

activate(Id, fresh) ->
    {ok, #{id => Id, items => 0, pid_seen => self()}};
activate(_Id, {snapshot, S}) ->
    {ok, S#{pid_seen := self()}}.

handle_call({add_priced, Sku, Qty}, _From, #{items := Items} = S) ->
    Total = dreamvm_grain:call({sync_pricing_grain, Sku}, Qty),
    S1 = S#{items := Items + Total},
    {reply, {ok, maps:get(items, S1), self()}, S1};
handle_call(get, _From, S) ->
    {reply, {ok, maps:get(items, S), self()}, S};
handle_call(passivate_now, _From, S) ->
    ok = dreamvm_grain:passivate(),
    {reply, {bye, self()}, S}.

handle_cast({bonus, Extra}, #{items := Items} = S) ->
    {noreply, S#{items := Items + Extra}};
handle_cast(passivate_for_race, S) ->
    ok = dreamvm_grain:passivate(),
    {noreply, S}.

passivate(S) ->
    case persistent_term:get(passivate_race_hook, none) of
        {DriverPid, GateRef} ->
            persistent_term:erase(passivate_race_hook),
            DriverPid ! {entered_passivate, GateRef, self()},
            receive
                {release_passivate, GateRef} -> ok
            after 2000 ->
                erlang:error(passivate_race_gate_timeout)
            end;
        none ->
            ok
    end,
    persistent_term:put(last_passivated_cart_items, maps:get(items, S)),
    {ok, S}.
"#;

    let stateless_erl = r#"
-module(core_stateless_hash).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, _Restored) ->
    {ok, stateless}.

handle_call({mul, X}, _From, State) ->
    {reply, {worker, self(), X * 9}, State}.
"#;

    let driver_erl = r#"
-module(core_grain_driver).
-export([run_base/0]).

wait_until_waiting(Pid, 0) ->
    erlang:error({caller_not_waiting, erlang:process_info(Pid, status)});
wait_until_waiting(Pid, Retries) ->
    case erlang:process_info(Pid, status) of
        {status, waiting} ->
            ok;
        _ ->
            erlang:yield(),
            wait_until_waiting(Pid, Retries - 1)
    end.

run_base() ->
    ok = dreamvm_grain:register_type(core_cart_grain, #{durability => snapshot}),
    ok = dreamvm_grain:register_type(core_stateless_hash, #{mode => {stateless_worker, 3}}),

    %% Update Rust SyncGrainSpec unit price via cast, then call BEAM grain which calls Rust grain!
    ok = dreamvm_grain:cast({sync_pricing_grain, <<"sku-1">>}, 25),
    {ok, 75, Pid1} = dreamvm_grain:call({core_cart_grain, <<"u-1">>}, {add_priced, <<"sku-1">>, 3}),
    true = is_pid(Pid1),
    true = is_process_alive(Pid1),

    %% Real BEAM Actor observability (`process_info` & `monitor`).
    [{memory, Mem}, {reductions, Reds}] = erlang:process_info(Pid1, [memory, reductions]),
    true = (is_integer(Mem) andalso Mem > 0),
    true = (is_integer(Reds) andalso Reds > 0),
    MRef = erlang:monitor(process, Pid1),

    ok = dreamvm_grain:cast({core_cart_grain, <<"u-1">>}, {bonus, 5}),
    {ok, 80, Pid1} = dreamvm_grain:call({core_cart_grain, <<"u-1">>}, get),

    %% Observability info/0 and info/1 before passivation.
    Info0 = dreamvm_grain:info(),
    true = (maps:get(active_grains, Info0) >= 1),
    TypeInfo = dreamvm_grain:info(core_cart_grain),
    true = (maps:get(grain_type, TypeInfo) =:= core_cart_grain),
    true = (maps:get(durability, TypeInfo) =:= snapshot),
    KeyInfo = dreamvm_grain:info({core_cart_grain, <<"u-1">>}),
    true = (maps:get(status, KeyInfo) =:= active),
    true = (maps:get(pid, KeyInfo) =:= Pid1),

    %% Cooperative passivation exits the actor cleanly (`DOWN` normal) & persists snapshot!
    {bye, Pid1} = dreamvm_grain:call({core_cart_grain, <<"u-1">>}, passivate_now),
    receive
        {'DOWN', MRef, process, Pid1, normal} -> ok
    after 2000 ->
        erlang:error(missing_grain_down)
    end,
    80 = persistent_term:get(last_passivated_cart_items),

    %% Re-activating spawns a fresh Actor PID with durable state 80 intact!
    {ok, 80, Pid2} = dreamvm_grain:call({core_cart_grain, <<"u-1">>}, get),
    true = (Pid2 =/= Pid1),

    %% Regression: queued `dreamvm_grain:call` arriving during passivation freeze (`ReactivateLocal`)
    %% delivers reply promptly on Tokio-free `beam-core,grains`!
    DriverPid = self(),
    GateRef = make_ref(),
    persistent_term:put(passivate_race_hook, {DriverPid, GateRef}),
    ok = dreamvm_grain:cast({core_cart_grain, <<"u-1">>}, passivate_for_race),
    FreezingPid =
        receive
            {entered_passivate, GateRef, FPid} -> FPid
        after 2000 ->
            erlang:error(missing_entered_passivate)
        end,
    true = (FreezingPid =:= Pid2),
    CallerPid = spawn(fun() ->
        DriverPid ! {calling_during_freeze, GateRef},
        Res = dreamvm_grain:call({core_cart_grain, <<"u-1">>}, {add_priced, <<"sku-1">>, 2}, 2000),
        DriverPid ! {freeze_call_reply, GateRef, Res}
    end),
    receive
        {calling_during_freeze, GateRef} -> ok
    after 2000 ->
        erlang:error(missing_calling_during_freeze)
    end,
    ok = wait_until_waiting(CallerPid, 10000),
    %% The freezing activation still owns the grain: no other activation serves the call.
    receive
        {freeze_call_reply, GateRef, Early} -> erlang:error({served_during_freeze, Early})
    after 200 ->
        ok
    end,
    Passivations = maps:get(total_passivations, dreamvm_grain:info()),
    FreezingPid ! {release_passivate, GateRef},
    {ok, 130, Pid3} =
        receive
            {freeze_call_reply, GateRef, ReplyVal} -> ReplyVal
        after 2000 ->
            erlang:error(missing_freeze_call_reply)
        end,
    true = is_pid(Pid3),
    true = (Pid3 =/= FreezingPid),
    %% The passivation that handed its mail on still counts as one.
    true = (maps:get(total_passivations, dreamvm_grain:info()) =:= Passivations + 1),

    %% StatelessWorker pool starts a distinct worker per call up to its cap of 3!
    {worker, WPid1, 63} = dreamvm_grain:call({core_stateless_hash, 0}, {mul, 7}),
    {worker, WPid2, 63} = dreamvm_grain:call({core_stateless_hash, 0}, {mul, 7}),
    {worker, WPid3, 63} = dreamvm_grain:call({core_stateless_hash, 0}, {mul, 7}),
    true = is_pid(WPid1),
    true = (WPid2 =/= WPid1),
    true = (WPid3 =/= WPid1),
    true = (WPid3 =/= WPid2),
    ok.
"#;

    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("sandbox_grain_probe", sandbox_probe_erl),
            ("core_cart_grain", cart_erl),
            ("core_stateless_hash", stateless_erl),
            ("core_grain_driver", driver_erl),
        ],
    );

    // 1. Verify `ScriptSandbox` (`SandboxSurface::PureScript`) strictly rejects `dreamvm_grain`!
    let probe_beam = fs::read(ebin.join("sandbox_grain_probe.beam")).expect("read probe beam");
    let mut sandbox = ScriptSandboxBuilder::new()
        .with_beam_module_named("sandbox_grain_probe", &probe_beam)
        .with_beam_module_named("dreamvm_grain", DREAMVM_GRAIN_MODULE_BEAM)
        .build()
        .expect("build pure_script sandbox");

    let direct_err = sandbox
        .eval_call::<OwnedTerm>("dreamvm_grain", "info", (), 20_000)
        .expect_err("PureScript must block direct dreamvm_grain:info/0");
    assert_eq!(
        direct_err,
        ScriptEvalError::Undef {
            module: "dreamvm_grain".to_owned(),
            function: "info".to_owned(),
            arity: 0,
        }
    );

    let indirect_err = sandbox
        .eval_call::<OwnedTerm>("sandbox_grain_probe", "try_grain_info", (), 20_000)
        .expect_err("PureScript must block indirect dreamvm_grain:info/0");
    assert!(
        matches!(
            indirect_err,
            ScriptEvalError::Undef { .. } | ScriptEvalError::Exception { .. }
        ),
        "expected Undef or undef Exception in PureScript sandbox, got {indirect_err:?}"
    );

    // 2. Verify Tokio-free `VmIsolate` runs Erlang grains and the Rust `SyncGrainSpec`!
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    host.register_sync_grain::<SyncPricingGrain>(Arc::new(InMemoryGrainStore::new()))
        .expect("register SyncPricingGrain");

    assert_eval_ok(&mut vm, "core_grain_driver", "run_base");
}

/// The Elixir grain leg has its own named outcome and requires the pinned
/// Elixir compiler: an absent toolchain fails here instead of a combined
/// test reporting success over a skipped leg.
#[test]
fn an_elixir_grain_counter_roundtrips_through_dreamvm_grain() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let driver_erl = r#"
-module(core_elixir_driver).
-export([run_elixir/0]).

run_elixir() ->
    ok = 'Elixir.CoreElixirCounter':register_grain(),
    {ok, 15} = 'Elixir.DreamVM.Grain':call({'Elixir.CoreElixirCounter', <<"elx-1">>}, {inc, 15}),
    {ok, 22} = dreamvm_grain:call({'Elixir.CoreElixirCounter', <<"elx-1">>}, {inc, 7}),
    ok.
"#;

    let elixir_src = r#"
defmodule CoreElixirCounter do
  use DreamVM.Grain,
    mode: :single,
    durability: :snapshot

  @impl true
  def activate(_id, :fresh), do: {:ok, 0}
  def activate(_id, {:snapshot, s}), do: {:ok, s}

  @impl true
  def handle_call({:inc, n}, _from, s) do
    s1 = s + n
    {:reply, {:ok, s1}, s1}
  end
end
"#;

    let ebin = compile_erl_batch(tmp.path(), &[("core_elixir_driver", driver_erl)]);
    let elixir = compile_elixir_file(tmp.path(), &ebin, "core_elixir_counter", elixir_src);
    let mut vm = new_core_vm_with_ebin(&ebin, Some(&elixir));
    assert_eval_ok(&mut vm, "core_elixir_driver", "run_elixir");
}

// ============================================================================
// 2. BEAM `state_rev: u64` Reentrancy Lost-Update Guard (`call_chain` & `interleave`)
// ============================================================================

#[test]
fn beam_state_rev_lost_update_guard_call_and_continue_and_conflict_rejection() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let guard_grain_erl = r#"
-module(reentrant_guard_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_continue/2]).

activate(_Id, fresh) ->
    {ok, 10};
activate(_Id, {snapshot, S}) ->
    {ok, S}.

handle_call(get, _From, S) ->
    {reply, S};
handle_call({inner_mul, K}, _From, S) ->
    {reply, S * K, S * K};
handle_call({bounce_to, OriginId, K}, _From, _S) ->
    R = dreamvm_grain:call({reentrant_guard_grain, OriginId}, {inner_mul, K}),
    {reply, R};
handle_call({safe_put_and_refresh, PeerId}, _From, S) ->
    ok = dreamvm_grain:put_state(S + 5),
    _ = dreamvm_grain:call({reentrant_guard_grain, PeerId}, {bounce_to, <<"A-safe">>, 2}),
    Latest = dreamvm_grain:state(),
    {reply, Latest + 1, Latest + 1};
handle_call({safe_two_tuple, PeerId}, _From, _S) ->
    _ = dreamvm_grain:call({reentrant_guard_grain, PeerId}, {bounce_to, <<"A-2tup">>, 3}),
    Latest = dreamvm_grain:state(),
    {reply, {observed, Latest}};
handle_call({safe_continue, PeerId}, _From, _S) ->
    {call_and_continue,
     {reentrant_guard_grain, PeerId},
     {bounce_to, <<"A-cont">>, 4},
     3000,
     after_bounce};
handle_call({buggy_stale_3tuple, PeerId}, _From, StaleS0) ->
    _ = dreamvm_grain:call({reentrant_guard_grain, PeerId}, {bounce_to, <<"A-stale">>, 5}),
    %% BUGGY HANDLER: returns 3-tuple `{reply, _, StaleS0 + 1}` without calling `dreamvm_grain:state/0`!
    {reply, would_clobber, StaleS0 + 1};
handle_call({buggy_stale_noreply, PeerId, NotifyPid}, From, StaleS0) ->
    _ = dreamvm_grain:call({reentrant_guard_grain, PeerId}, {bounce_to, <<"A-noreply">>, 6}),
    NotifyPid ! {from_seen, From},
    {noreply, StaleS0 + 1}.

handle_continue({after_bounce, InnerVal}, LatestState) ->
    %% `LatestState` MUST already reflect the inner `10 * 4 = 40` update!
    {reply, {InnerVal, LatestState + 2}, LatestState + 2}.
"#;

    let interleave_erl = r#"
-module(interleave_guard_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, _Restored) ->
    {ok, 100}.

handle_call({slow_stale, WaiterGate}, _From, StaleS0) ->
    %% Park briefly via helper grain while concurrent caller mutates this grain!
    _ = dreamvm_grain:call({interleave_helper_grain, <<"h">>}, {hold, WaiterGate}),
    {reply, stale_overwrite, StaleS0 + 1};
handle_call({fast_add, Delta}, _From, S) ->
    {reply, S + Delta, S + Delta};
handle_call(get, _From, S) ->
    {reply, S}.
"#;

    let helper_erl = r#"
-module(interleave_helper_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, _Restored) ->
    {ok, ok}.

handle_call({hold, GatePid}, _From, S) ->
    GatePid ! {entered_hold, self()},
    receive
        release_hold -> ok
    after 2000 ->
        erlang:error(hold_timeout)
    end,
    {reply, released, S}.
"#;

    let no_continue_erl = r#"
-module(no_continue_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, _Restored) ->
    {ok, none}.

handle_call(forward, _From, _S) ->
    {call_and_continue, {interleave_guard_grain, <<"I-nc">>}, {fast_add, 1}, 3000, forwarded}.
"#;

    let driver_erl = r#"
-module(state_rev_driver).
-export([run/0]).

run() ->
    ok = dreamvm_grain:register_type(reentrant_guard_grain, #{
        reentrancy => call_chain,
        durability => journal
    }),
    ok = dreamvm_grain:register_type(interleave_guard_grain, #{
        reentrancy => interleave,
        durability => none
    }),
    ok = dreamvm_grain:register_type(interleave_helper_grain, #{
        reentrancy => interleave,
        durability => none
    }),

    %% 1. `put_state/1` + reentrant `B -> A` + `state/0` refresh -> `(10 + 5) * 2 + 1 = 31`!
    31 = dreamvm_grain:call({reentrant_guard_grain, <<"A-safe">>}, {safe_put_and_refresh, <<"B">>}),
    31 = dreamvm_grain:call({reentrant_guard_grain, <<"A-safe">>}, get),

    %% 2. `{reply, Reply}` 2-tuple preserves inner `10 * 3 = 30` state without overwriting!
    {observed, 30} = dreamvm_grain:call({reentrant_guard_grain, <<"A-2tup">>}, {safe_two_tuple, <<"B">>}),
    30 = dreamvm_grain:call({reentrant_guard_grain, <<"A-2tup">>}, get),

    %% 3. `{call_and_continue, ...}` passes post-await `LatestState = 40` to `handle_continue/2` -> `42`!
    {40, 42} = dreamvm_grain:call({reentrant_guard_grain, <<"A-cont">>}, {safe_continue, <<"B">>}),
    42 = dreamvm_grain:call({reentrant_guard_grain, <<"A-cont">>}, get),

    %% 4. Stale 3-tuple `{reply, _, StaleS0 + 1}` after reentrant mutation MUST reject with
    %%    `{error, {reentrant_state_conflict, StartRev, CurrentRev}}` and preserve `50`!
    {error, {reentrant_state_conflict, StartR, CurR}} =
        dreamvm_grain:call({reentrant_guard_grain, <<"A-stale">>}, {buggy_stale_3tuple, <<"B">>}),
    true = (CurR > StartR),
    50 = dreamvm_grain:call({reentrant_guard_grain, <<"A-stale">>}, get),

    %% 5. Stale `{noreply, StaleS0 + 1}` also rejects and preserves `60`, and the
    %%    callback observes the invoking process as its `From`!
    Self = self(),
    {error, {reentrant_state_conflict, NoRepStart, NoRepCur}} =
        dreamvm_grain:call({reentrant_guard_grain, <<"A-noreply">>}, {buggy_stale_noreply, <<"B">>, Self}),
    true = (NoRepCur > NoRepStart),
    receive {from_seen, Caller} when Caller =:= Self -> ok
            after 1000 -> erlang:error(missing_from_seen) end,
    60 = dreamvm_grain:call({reentrant_guard_grain, <<"A-noreply">>}, get),

    %% 6. `reentrancy => interleave`: unrelated caller mutates while outer turn awaits helper ->
    %%    outer stale 3-tuple rejected with `reentrant_state_conflict` and `125` preserved!
    spawn_link(fun() ->
        Res = dreamvm_grain:call({interleave_guard_grain, <<"I-1">>}, {slow_stale, Self}),
        Self ! {slow_done, Res}
    end),
    HoldPid = receive {entered_hold, HP} -> HP after 2000 -> erlang:error(no_hold_enter) end,
    125 = dreamvm_grain:call({interleave_guard_grain, <<"I-1">>}, {fast_add, 25}),
    HoldPid ! release_hold,
    SlowRes = receive {slow_done, R} -> R after 2000 -> erlang:error(no_slow_done) end,
    {error, {reentrant_state_conflict, IStart, ICur}} = SlowRes,
    true = (ICur > IStart),
    125 = dreamvm_grain:call({interleave_guard_grain, <<"I-1">>}, get),

    %% 7. `{call_and_continue, ...}` without `handle_continue/2` fails the turn before the
    %%    outbound call: the target never sees the request.
    ok = dreamvm_grain:register_type(no_continue_grain, #{durability => none}),
    {error, missing_handle_continue} =
        dreamvm_grain:call({no_continue_grain, <<"nc">>}, forward),
    100 = dreamvm_grain:call({interleave_guard_grain, <<"I-nc">>}, get),
    ok.
"#;

    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("reentrant_guard_grain", guard_grain_erl),
            ("interleave_guard_grain", interleave_erl),
            ("interleave_helper_grain", helper_erl),
            ("no_continue_grain", no_continue_erl),
            ("state_rev_driver", driver_erl),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    assert_eval_ok(&mut vm, "state_rev_driver", "run");
}

// ============================================================================
// 3. Journal `EffectCompletion` Replay, Mid-Turn `persist`, `RequestId` Dedup,
//    & `DREAM_GRAIN_SNAP_V1` Dual-Lane (`FastLane` vs `PortableEtf` + Corrupt Reject)
// ============================================================================

#[test]
fn beam_journal_effect_replay_mid_turn_persist_dedup_and_dual_lane_grain_snap_v1() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let ledger_peer_erl = r#"
-module(ledger_peer_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, _Restored) ->
    {ok, ok}.

handle_call({authorize, Amount}, _From, S) ->
    N = persistent_term:get(ledger_peer_calls, 0) + 1,
    persistent_term:put(ledger_peer_calls, N),
    {reply, {approved, Amount + 5}, S}.
"#;

    let wallet_erl = r#"
-module(journal_wallet_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_cast/2]).

activate(_Id, fresh) ->
    {ok, 0};
activate(_Id, {snapshot, S}) ->
    {ok, S}.

handle_call({deposit_with_effects, Amount}, _From, S) ->
    Execs = persistent_term:get(wallet_deposit_execs, 0) + 1,
    persistent_term:put(wallet_deposit_execs, Execs),
    %% Mid-turn persist + external effect + outbound grain call!
    ok = dreamvm_grain:persist(S + Amount),
    FeeBonus = dreamvm_grain:effect(ext_gateway, fun() ->
        EN = persistent_term:get(wallet_ext_effects, 0) + 1,
        persistent_term:put(wallet_ext_effects, EN),
        10
    end),
    {approved, AuthVal} = dreamvm_grain:call({ledger_peer_grain, <<"p1">>}, {authorize, Amount}),
    NewS = S + AuthVal + FeeBonus,
    {reply, NewS, NewS};
handle_call(get, _From, S) ->
    {reply, S}.

handle_cast({ephemeral_bump, V}, S) ->
    %% With `journal_filter => calls_and_reminders_only`, casts update RAM only!
    {noreply, S + V}.
"#;

    let snap_grains_erl = r#"
-module(snap_fast_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, fresh) ->
    {ok, #{nums => [1, 2, 3, 4], tag => ok, text => <<"fast-lane-raw-words">>}};
activate(_Id, {snapshot, S}) ->
    {ok, S}.

handle_call({put_tag, V}, _From, S) ->
    S1 = S#{val => V},
    {reply, ok, S1};
handle_call(read_val, _From, S) ->
    {reply, {maps:get(val, S), maps:get(text, S)}}.
"#;

    let snap_identity_erl = r#"
-module(snap_etf_identity_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, fresh) ->
    {ok, #{mul => 7, token => make_ref(), creator => self()}};
activate(_Id, {snapshot, S}) ->
    {ok, S}.

handle_call({arm_mul, Factor}, _From, #{creator := C} = S) ->
    Tok = make_ref(),
    {reply, {armed, Tok, C}, S#{mul := Factor, token := Tok}};
handle_call({apply_mul, Input}, _From, #{mul := M, token := Tok, creator := C}) ->
    {reply, {Input * M, Tok, C}}.
"#;

    let driver_erl = r#"
-module(journal_and_snap_driver).
-export([phase1_live/0, phase2_replay_after_crash/0, phase2_wake_fast_lane_grain/0,
         phase2_wake_identity_grain/0, phase3_corrupt_check/0, phase4_after_repair/0]).

phase1_live() ->
    persistent_term:put(ledger_peer_calls, 0),
    persistent_term:put(wallet_deposit_execs, 0),
    persistent_term:put(wallet_ext_effects, 0),

    ok = dreamvm_grain:register_type(ledger_peer_grain, #{durability => none}),
    ok = dreamvm_grain:register_type(journal_wallet_grain, #{
        durability => journal,
        journal_filter => calls_and_reminders_only
    }),
    ok = dreamvm_grain:register_type(snap_fast_grain, #{durability => snapshot}),
    ok = dreamvm_grain:register_type(snap_etf_identity_grain, #{durability => snapshot}),

    %% Deposit 40 with request_id => 999111 -> AuthVal = 45, FeeBonus = 10 -> NewS = 55!
    55 = dreamvm_grain:call(
        {journal_wallet_grain, <<"w-1">>},
        {deposit_with_effects, 40},
        #{request_id => 999111}
    ),
    %% Second journaled turn without mid-turn snapshot so WAL has trailing entries to replay!
    95 = dreamvm_grain:call(
        {journal_wallet_grain, <<"w-1">>},
        {deposit_with_effects, 25},
        #{request_id => 999222}
    ),
    %% One live effect per deposit so far.
    2 = persistent_term:get(wallet_ext_effects),
    2 = persistent_term:get(ledger_peer_calls),

    %% Ephemeral cast (`calls_and_reminders_only` -> NOT journaled!).
    ok = dreamvm_grain:cast({journal_wallet_grain, <<"w-1">>}, {ephemeral_bump, 500}),
    595 = dreamvm_grain:call({journal_wallet_grain, <<"w-1">>}, get),

    %% Populate fast-lane pure-data grain and ETF-fallback identity-bearing grain!
    ok = dreamvm_grain:call({snap_fast_grain, <<"f-1">>}, {put_tag, 4242}),
    {armed, Tok, Creator} = dreamvm_grain:call({snap_etf_identity_grain, <<"id-1">>}, {arm_mul, 6}),
    true = is_reference(Tok) andalso is_pid(Creator),
    persistent_term:put(snap_identities, {Tok, Creator}),
    ok.

phase2_replay_after_crash() ->
    %% Wallet was hard-evicted without passivating:
    %% - Replays journaled calls -> recovers `95` (NOT ephemeral cast `500`!).
    %% - External `effect/2` and outbound `ledger_peer_grain` call MUST NOT re-execute on replay!
    95 = dreamvm_grain:call({journal_wallet_grain, <<"w-1">>}, get),
    2 = persistent_term:get(wallet_ext_effects),
    2 = persistent_term:get(ledger_peer_calls),

    %% Duplicate `request_id => 999222` after crash recovery hits restored dedup ring!
    ExecsBefore = persistent_term:get(wallet_deposit_execs),
    95 = dreamvm_grain:call(
        {journal_wallet_grain, <<"w-1">>},
        {deposit_with_effects, 999},
        #{request_id => 999222}
    ),
    ExecsBefore = persistent_term:get(wallet_deposit_execs),
    ok.

%% Woken on its own so the host-wide per-lane restore counters can be sampled
%% between the two fixture grains' wakes.
phase2_wake_fast_lane_grain() ->
    {4242, <<"fast-lane-raw-words">>} = dreamvm_grain:call({snap_fast_grain, <<"f-1">>}, read_val),
    ok.

phase2_wake_identity_grain() ->
    %% The restored state holds the very reference and pid it stored.
    {Tok, Creator} = persistent_term:get(snap_identities),
    {54, Tok, Creator} = dreamvm_grain:call({snap_etf_identity_grain, <<"id-1">>}, {apply_mul, 9}),
    ok.

phase3_corrupt_check() ->
    Rejected = {error, {corrupt_snapshot, <<"invalid snapshot magic">>}},
    Rejected = dreamvm_grain:call({snap_fast_grain, <<"corrupt-1">>}, read_val),
    %% The rejected key keeps no activation: the next call loads the snapshot again.
    Rejected = dreamvm_grain:call({snap_fast_grain, <<"corrupt-1">>}, read_val),
    %% VM and healthy grains remain completely operational after corrupt snapshot rejection!
    {4242, <<"fast-lane-raw-words">>} = dreamvm_grain:call({snap_fast_grain, <<"f-1">>}, read_val),
    ok.

phase4_after_repair() ->
    %% With the bad record gone, the key activates fresh instead of repeating the rejection.
    ok = dreamvm_grain:call({snap_fast_grain, <<"corrupt-1">>}, {put_tag, 7}),
    {7, <<"fast-lane-raw-words">>} = dreamvm_grain:call({snap_fast_grain, <<"corrupt-1">>}, read_val),
    ok.
"#;

    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("ledger_peer_grain", ledger_peer_erl),
            ("journal_wallet_grain", wallet_erl),
            ("snap_fast_grain", snap_grains_erl),
            ("snap_etf_identity_grain", snap_identity_erl),
            ("journal_and_snap_driver", driver_erl),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());

    assert_eval_ok(&mut vm, "journal_and_snap_driver", "phase1_live");

    // Simulate hard crash on `journal_wallet_grain` (no passivation snapshot written!).
    let wallet_key = GrainKey::from_static("journal_wallet_grain", "w-1");
    host.evict_without_passivate_blocking(&wallet_key, Duration::from_secs(2))
        .expect("evict");

    // Gracefully passivate `snap_fast_grain` and `snap_etf_identity_grain` so both write `DREAM_GRAIN_SNAP_V1`!
    let fast_key = GrainKey::from_static("snap_fast_grain", "f-1");
    let identity_key = GrainKey::from_static("snap_etf_identity_grain", "id-1");
    host.passivate_grain_blocking(&fast_key, Duration::from_secs(2))
        .expect("passivate fast grain");
    host.passivate_grain_blocking(&identity_key, Duration::from_secs(2))
        .expect("passivate identity grain");

    let info_before = host.info();
    assert_eval_ok(
        &mut vm,
        "journal_and_snap_driver",
        "phase2_replay_after_crash",
    );
    // Each fixture grain's wake is sampled on its own: waking the pure-data
    // grain moves only the fast-lane counter, and waking the identity-bearing
    // grain moves only the portable-ETF counter. A swap of the two per-lane
    // restore counters at the restore site cannot satisfy both wake samples.
    assert_eval_ok(
        &mut vm,
        "journal_and_snap_driver",
        "phase2_wake_fast_lane_grain",
    );
    let after_fast = host.info();
    assert!(
        after_fast.fast_lane_restores > info_before.fast_lane_restores,
        "waking the pure-data snapshot grain must count FastLane restores"
    );
    assert_eq!(
        after_fast.etf_fallback_restores, info_before.etf_fallback_restores,
        "waking the pure-data snapshot grain must not count a portable-ETF restore"
    );
    assert_eval_ok(
        &mut vm,
        "journal_and_snap_driver",
        "phase2_wake_identity_grain",
    );
    let after_identity = host.info();
    assert!(
        after_identity.etf_fallback_restores > after_fast.etf_fallback_restores,
        "waking the identity-bearing snapshot grain must count portable-ETF restores"
    );
    assert_eq!(
        after_identity.fast_lane_restores, after_fast.fast_lane_restores,
        "waking the identity-bearing snapshot grain must not count a fast-lane restore"
    );

    // Inject a tampered `DREAM_GRAIN_SNAP_V1` record into `default_store` and assert safe error value!
    let corrupt_key = GrainKey::from_static("snap_fast_grain", "corrupt-1");
    let store = host.default_store();
    let loaded = store.fence_bump_and_load(&corrupt_key, 1).unwrap();
    let mut bad_bytes = b"DGS1\x01\x00\x00\x00tampered-corrupt-header-payload".to_vec();
    bad_bytes.resize(96, 0xFF);
    store
        .put_snapshot(
            &corrupt_key,
            loaded.epoch,
            &SnapshotRecord {
                epoch: loaded.epoch,
                last_turn_seq: 1,
                schema: 1,
                payload_kind: SnapshotPayloadKind::FastLaneAndEtf,
                bytes: bad_bytes,
                dedup_entries: Vec::new(),
            },
            1,
        )
        .unwrap();

    assert_eval_ok(&mut vm, "journal_and_snap_driver", "phase3_corrupt_check");

    assert!(store.purge_grain(&corrupt_key).expect("purge"));
    assert_eval_ok(&mut vm, "journal_and_snap_driver", "phase4_after_repair");
}

// ============================================================================
// 4. Rolling `v1 -> v2` `upcast/2` + `upcast_entry/2` + `dreamvm_grain:rewrite/1`,
//    Durable `ReminderId` (`one_shot` & `repeating`) + `cancel_reminder/1`,
//    & `1,050`-Grain Activation + Eviction Storm
// ============================================================================

#[test]
fn beam_schema_upcast_rewrite_reminders_and_activation_storm() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let mig_v1_erl = r#"
-module(mig_acct_v1).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, fresh) ->
    {ok, {v1_acct, 10}};
activate(_Id, {snapshot, S}) ->
    {ok, S}.

handle_call({credit_v1, N}, _From, {v1_acct, Bal}) ->
    NewS = {v1_acct, Bal + N},
    {reply, Bal + N, NewS};
handle_call(checkpoint, _From, S) ->
    ok = dreamvm_grain:persist(S),
    {reply, persisted, S}.
"#;

    let mig_v2_erl = r#"
-module(mig_acct_v2).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, upcast/2, upcast_entry/2]).

activate(_Id, fresh) ->
    {ok, #{ver => 2, bal => 10, currency => <<"EUR">>}};
activate(_Id, {snapshot, S}) ->
    {ok, S}.

upcast(1, {v1_acct, Bal}) ->
    {ok, #{ver => 2, bal => Bal, currency => <<"EUR">>}}.

upcast_entry(1, {credit_v1, N}) ->
    {ok, {credit_v2, N, <<"EUR">>}};
upcast_entry(1, checkpoint) ->
    {ok, checkpoint}.

handle_call({credit_v2, N, Cur}, _From, #{bal := Bal} = S) ->
    S1 = S#{bal := Bal + N, currency := Cur},
    {reply, maps:get(bal, S1), S1};
handle_call(checkpoint, _From, S) ->
    {reply, persisted, S};
handle_call(inspect, _From, S) ->
    {reply, S}.
"#;

    let mig_v2_strict_erl = r#"
-module(mig_acct_v2_strict).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, fresh) ->
    {ok, #{ver => 2, bal => 10, currency => <<"EUR">>}};
activate(_Id, {snapshot, S}) ->
    {ok, S}.

handle_call({credit_v2, N, Cur}, _From, #{bal := Bal} = S) ->
    S1 = S#{bal := Bal + N, currency := Cur},
    {reply, maps:get(bal, S1), S1};
handle_call(checkpoint, _From, S) ->
    {reply, persisted, S};
handle_call(inspect, _From, S) ->
    {reply, S}.
"#;

    let rem_erl = r#"
-module(beam_alarm_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_reminder/2]).

activate(_Id, fresh) ->
    {ok, []};
activate(_Id, {snapshot, Hits}) ->
    {ok, Hits}.

handle_call({arm, OneShotDue, RepDue, Interval}, _From, Hits) ->
    {ok, Id1} = dreamvm_grain:schedule_reminder(once_alarm, {one_shot, OneShotDue}, once_tag),
    {ok, Id2} = dreamvm_grain:schedule_reminder(rep_alarm, {repeating, RepDue, Interval}, rep_tag),
    {reply, {Id1, Id2}, Hits};
handle_call({cancel, Id}, _From, Hits) ->
    Res = dreamvm_grain:cancel_reminder(Id),
    {reply, Res, Hits};
handle_call(hits, _From, Hits) ->
    {reply, Hits}.

handle_reminder(#{name := Name, payload := Payload}, Hits) ->
    NewHits = Hits ++ [{Name, Payload}],
    ok = dreamvm_grain:persist(NewHits),
    {ok, NewHits}.
"#;

    let storm_erl = r#"
-module(storm_counter_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, fresh) ->
    {ok, 0};
activate(_Id, {snapshot, V}) ->
    {ok, V}.

handle_call({set_val, V}, _From, _S) ->
    {reply, V, V};
handle_call(get_val, _From, S) ->
    {reply, S}.
"#;

    let driver_erl = r#"
-module(upcast_rem_storm_driver).
-export([
    seed_v1/0,
    upgrade_and_rewrite_v2/0,
    wake_strict_v2/0,
    arm_reminders/0,
    verify_reminders_fired_and_cancel/0,
    verify_reminders_stopped/0,
    run_storm/1,
    verify_storm_after_sweep/0
]).

seed_v1() ->
    ok = dreamvm_grain:register_type(mig_acct, #{
        module => mig_acct_v1,
        durability => journal,
        schema => 1
    }),
    %% Write v1 snapshot + trailing v1 journal call on 2 accounts, v1 snapshot-only on `a3`,
    %% and journal-only (`snapshot == None`) v1 calls on `a4_journal_only`!
    30 = dreamvm_grain:call({mig_acct, <<"a1">>}, {credit_v1, 20}),
    persisted = dreamvm_grain:call({mig_acct, <<"a1">>}, checkpoint),
    37 = dreamvm_grain:call({mig_acct, <<"a1">>}, {credit_v1, 7}),

    50 = dreamvm_grain:call({mig_acct, <<"a2">>}, {credit_v1, 40}),
    persisted = dreamvm_grain:call({mig_acct, <<"a2">>}, checkpoint),
    59 = dreamvm_grain:call({mig_acct, <<"a2">>}, {credit_v1, 9}),

    70 = dreamvm_grain:call({mig_acct, <<"a3">>}, {credit_v1, 60}),
    persisted = dreamvm_grain:call({mig_acct, <<"a3">>}, checkpoint),

    25 = dreamvm_grain:call({mig_acct, <<"a4_journal_only">>}, {credit_v1, 15}),
    31 = dreamvm_grain:call({mig_acct, <<"a4_journal_only">>}, {credit_v1, 6}),
    ok.

upgrade_and_rewrite_v2() ->
    ok = dreamvm_grain:register_type(mig_acct, #{
        module => mig_acct_v2,
        durability => journal,
        schema => 2
    }),
    %% Wake `a1` lazily BEFORE background rewrite -> upcasts v1 snap + v1 trailing journal entry!
    #{ver := 2, bal := 37, currency := <<"EUR">>} =
        dreamvm_grain:call({mig_acct, <<"a1">>}, inspect),

    %% Background rewrite compacts non-resident `a2`, `a3`, and journal-only `a4_journal_only` (`{ok, 3}`)!
    {ok, 3} = dreamvm_grain:rewrite(mig_acct),
    ok.

wake_strict_v2() ->
    %% Re-register with `mig_acct_v2_strict` (which exports NO `upcast/2` and NO `upcast_entry/2`!)
    %% proving `rewrite/1` persisted schema-2 snapshots + journals so cold wake needs zero v1 upcasts!
    ok = dreamvm_grain:register_type(mig_acct, #{
        module => mig_acct_v2_strict,
        durability => journal,
        schema => 2
    }),
    #{ver := 2, bal := 59, currency := <<"EUR">>} =
        dreamvm_grain:call({mig_acct, <<"a2">>}, inspect),
    #{ver := 2, bal := 70, currency := <<"EUR">>} =
        dreamvm_grain:call({mig_acct, <<"a3">>}, inspect),
    #{ver := 2, bal := 31, currency := <<"EUR">>} =
        dreamvm_grain:call({mig_acct, <<"a4_journal_only">>}, inspect),
    ok.

arm_reminders() ->
    ok = dreamvm_grain:register_type(beam_alarm_grain, #{durability => snapshot}),
    BaseDue = erlang:system_time(millisecond) + 600000,
    {OnceId, RepId} = dreamvm_grain:call(
        {beam_alarm_grain, <<"r1">>},
        {arm, BaseDue, BaseDue + 100, 1000000}
    ),
    true = OnceId =/= RepId,
    persistent_term:put(saved_rep_id, RepId),
    ok.

verify_reminders_fired_and_cancel() ->
    Hits = dreamvm_grain:call({beam_alarm_grain, <<"r1">>}, hits),
    [{<<"once_alarm">>, once_tag}, {<<"rep_alarm">>, rep_tag}] = Hits,
    RepId = persistent_term:get(saved_rep_id),
    {ok, true} = dreamvm_grain:call({beam_alarm_grain, <<"r1">>}, {cancel, RepId}),
    ok.

verify_reminders_stopped() ->
    [{<<"once_alarm">>, once_tag}, {<<"rep_alarm">>, rep_tag}] =
        dreamvm_grain:call({beam_alarm_grain, <<"r1">>}, hits),
    ok.

run_storm(Count) ->
    ok = dreamvm_grain:register_type(storm_counter_grain, #{
        durability => snapshot,
        max_concurrent_activations => 64,
        idle_timeout => 1
    }),
    %% Overlapping callers, each activating every `Callers`-th key.
    Callers = 8,
    Parent = self(),
    Pids = [
        spawn_link(fun() ->
            storm_loop(First, Count, Callers),
            Parent ! {storm_done, self()}
        end)
     || First <- lists:seq(1, Callers)
    ],
    [
        receive
            {storm_done, Pid} -> ok
        after 60000 -> error({storm_caller_stuck, Pid})
        end
     || Pid <- Pids
    ],
    ok.

storm_loop(I, Count, _Step) when I > Count ->
    ok;
storm_loop(I, Count, Step) ->
    Key = {storm_counter_grain, I},
    V = I * 3,
    V = dreamvm_grain:call(Key, {set_val, V}),
    storm_loop(I + Step, Count, Step).

verify_storm_after_sweep() ->
    %% Every storm grain passivated, not only the sampled ones read below.
    #{active_grains := 0} = dreamvm_grain:info(storm_counter_grain),
    3 = dreamvm_grain:call({storm_counter_grain, 1}, get_val),
    1575 = dreamvm_grain:call({storm_counter_grain, 525}, get_val),
    3150 = dreamvm_grain:call({storm_counter_grain, 1050}, get_val),
    ok.
"#;

    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("mig_acct_v1", mig_v1_erl),
            ("mig_acct_v2", mig_v2_erl),
            ("mig_acct_v2_strict", mig_v2_strict_erl),
            ("beam_alarm_grain", rem_erl),
            ("storm_counter_grain", storm_erl),
            ("upcast_rem_storm_driver", driver_erl),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());

    // 1. Rolling v1 -> v2 upcast + upcast_entry + background rewrite/1:
    assert_eval_ok(&mut vm, "upcast_rem_storm_driver", "seed_v1");
    for id in ["a1", "a2", "a3", "a4_journal_only"] {
        host.evict_without_passivate_blocking(
            &GrainKey::from_static("mig_acct", id),
            Duration::from_secs(2),
        )
        .expect("evict");
    }
    // The seeded `a2` and `a4_journal_only` journal turns, as `(turn_seq, schema)`. The keys
    // are cold, so loading them fences no activation.
    let stored_turns = |id: &str| {
        let loaded = host
            .default_store()
            .fence_bump_and_load(&GrainKey::from_static("mig_acct", id), 1)
            .unwrap();
        let turns: Vec<(u64, u32)> = loaded
            .journal
            .iter()
            .filter_map(|rec| match rec {
                dreamvm_core_actor::grain::JournalRecord::TurnStart {
                    turn_seq, schema, ..
                } => Some((*turn_seq, *schema)),
                _ => None,
            })
            .collect();
        (loaded.snapshot.map(|snap| snap.schema), turns)
    };
    let seeded: Vec<_> = ["a2", "a4_journal_only"]
        .into_iter()
        .map(|id| {
            let (_, turns) = stored_turns(id);
            assert!(
                !turns.is_empty() && turns.iter().all(|&(_, schema)| schema == 1),
                "seeded schema-1 journal turns for {id}, got {turns:?}"
            );
            (id, turns)
        })
        .collect();
    assert_eval_ok(&mut vm, "upcast_rem_storm_driver", "upgrade_and_rewrite_v2");
    // The rewrite kept exactly the seeded turns, now at schema 2, beside a schema-2 snapshot
    // where there was one. A journal-only grain stays without a snapshot.
    for (id, turns) in seeded {
        let rewritten: Vec<(u64, u32)> = turns.iter().map(|&(seq, _)| (seq, 2)).collect();
        let snapshot = (id == "a2").then_some(2);
        assert_eq!(stored_turns(id), (snapshot, rewritten), "rewritten {id}");
    }
    assert_eval_ok(&mut vm, "upcast_rem_storm_driver", "wake_strict_v2");

    // 2. Durable `ReminderId` (`one_shot` & `repeating`) firing across passivation + `cancel_reminder/1`:
    assert_eval_ok(&mut vm, "upcast_rem_storm_driver", "arm_reminders");
    let alarm_key = GrainKey::from_static("beam_alarm_grain", "r1");
    host.passivate_grain_blocking(&alarm_key, Duration::from_secs(2))
        .expect("passivate alarm grain");

    // Tick reminder wheel +700s ahead: wakes `beam_alarm_grain` and delivers both reminders once!
    let now_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert_eq!(host.tick_due_reminders(now_epoch + 700_000), 2);
    // The tick queued both reminders on the grain ahead of the `hits` call below, and a
    // grain takes its mail in order, so the call sees both callbacks.
    assert_eval_ok(
        &mut vm,
        "upcast_rem_storm_driver",
        "verify_reminders_fired_and_cancel",
    );
    assert_eq!(host.tick_due_reminders(now_epoch + 5_000_000), 0);
    assert_eval_ok(
        &mut vm,
        "upcast_rem_storm_driver",
        "verify_reminders_stopped",
    );

    // 3. `1,050`-grain activation storm from overlapping callers under
    //    `max_concurrent_activations => 64`, then an idle sweep of every storm grain:
    let act_before = host.info().total_activations;
    let pass_before = host.info().total_passivations;
    match vm
        .run_scheduled_etf(
            "upcast_rem_storm_driver",
            "run_storm",
            &[Term::Integer(1050)],
        )
        .unwrap()
    {
        ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok" => {}
        other => panic!("run_storm failed: {other:?}"),
    }
    assert!(host.info().total_activations - act_before >= 1050);

    // Advance monotonic sweep timestamp well past `idle_timeout => 1ms` to passivate all 1,050 storm grains!
    host.sweep_idle_grains(u64::MAX / 4);
    std::thread::sleep(Duration::from_millis(50));
    let pass_delta = host.info().total_passivations - pass_before;
    assert!(
        pass_delta >= 1050,
        "expected >= 1050 storm grains passivated, got {pass_delta}"
    );
    assert_eval_ok(
        &mut vm,
        "upcast_rem_storm_driver",
        "verify_storm_after_sweep",
    );
}

// ============================================================================
// 5. Multi-Node Polyglot `VmCluster`:
//    - `Rust (Node 1, Journal) -> Elixir (Node 2) -> Rust (Node 1)` `CallChain` + Crash Replay
//    - Live BEAM Grain Teleportation (`TeleportOnly` & `dreamvm_grain:drain/1`) + `RequestId` Dedup
//    - Asymmetric Partition (`Consistency` `lease_ttl => 120` vs `Availability` `merge/3`)
//    - Zombie `StaleEpoch` Kill (`passivate/1` NOT called) & Same-Name `(NodeName, creation)` Restart
// ============================================================================

#[cfg(all(feature = "cluster", feature = "tokio"))]
mod polyglot_cluster_suite {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dreamvm_cluster::epmd::{EpmdLease, EpmdStrategy};
    use dreamvm_host_runtime::embedded_node::{NamedNodeConfig, NamedVm};
    use dreamvm_host_runtime::grain_host::{
        GrainCtx, GrainSpec, GrainStorageAdapter, ReentrancyPolicy, RequestId,
    };
    use dreamvm_host_runtime::{ShutdownOutcome, VmConfig};
    use dreamvm_nif::{Decode, Encode};
    use erly_symbols::{Atom, NodeName};

    static ELIXIR_BOUNCE_CALLS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Debug, Encode, Decode)]
    enum PolyOrderCall {
        CheckoutViaElixir { elixir_id: String },
        ApplyDiscount(i64),
        ReadTotal,
    }

    struct PolyRustOrderGrain;

    impl GrainSpec for PolyRustOrderGrain {
        const GRAIN_TYPE: &'static str = "poly_rust_order";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Journal)
            .reentrancy(ReentrancyPolicy::CallChain);

        type Key = String;
        type State = i64;
        type Call = PolyOrderCall;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            100
        }

        async fn handle_call(req: PolyOrderCall, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            match req {
                PolyOrderCall::CheckoutViaElixir { elixir_id } => {
                    let my_id = ctx.id().clone();
                    ctx.update(|s| *s += 50); // 150 before outbound call to Elixir!
                    let tax: i64 = ctx
                        .call_dynamic_grain::<String, _, _>(
                            "Elixir.PolyElixirTaxGrain",
                            &elixir_id,
                            &(Atom::known("compute_and_discount"), my_id),
                        )
                        .await?;
                    Ok(ctx.update(|s| {
                        *s += tax;
                        *s
                    }))
                }
                PolyOrderCall::ApplyDiscount(d) => Ok(ctx.update(|s| {
                    *s -= d;
                    *s
                })),
                PolyOrderCall::ReadTotal => Ok(ctx.state(|s| *s)),
            }
        }
    }

    struct ElixirCounterHookGrain;

    impl GrainSpec for ElixirCounterHookGrain {
        const GRAIN_TYPE: &'static str = "poly_elixir_hook_counter";
        const OPTIONS: GrainOptions = GrainOptions::single();

        type Key = String;
        type State = ();
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) {}

        async fn handle_call(_req: i64, _ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            let n = ELIXIR_BOUNCE_CALLS.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(n as i64)
        }
    }

    /// Asserts that each member's ring holds every member at its current incarnation.
    fn assert_full_ring(vms: &[&NamedVm]) {
        let mut expected: Vec<_> = vms
            .iter()
            .map(|m| (m.name().as_str().to_owned(), m.creation()))
            .collect();
        expected.sort();
        for m in vms {
            let ring = m
                .node()
                .grain_host()
                .cluster_coordinator()
                .unwrap()
                .current_ring();
            let mut members: Vec<_> = ring
                .members()
                .iter()
                .map(|member| (member.node.as_str().to_owned(), member.creation))
                .collect();
            members.sort();
            assert_eq!(members, expected, "ring members on {}", m.name().as_str());
        }
    }

    fn build_polyglot_vm_config(
        otp: &OtpInstallation,
        elx: &ElixirInstallation,
        ebin: &Path,
    ) -> VmConfig {
        let mut cfg = VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .library_dir(elx.root().join("lib"))
            .library_dir(ebin);
        for entry in fs::read_dir(ebin).expect("read ebin") {
            let p = entry.unwrap().path();
            if p.extension().and_then(|s| s.to_str()) == Some("beam") {
                let fname = p.file_name().unwrap().to_string_lossy();
                if fname != "dreamvm_grain.beam" && fname != "Elixir.DreamVM.Grain.beam" {
                    cfg = cfg.with_beam_bytes(fs::read(&p).unwrap());
                }
            }
        }
        cfg
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn polyglot_multi_node_cluster_rust_elixir_reentrancy_teleport_partition_and_zombie() {
        let otp = OtpInstallation::discover().expect("pinned OTP");
        let tmp = tempfile::tempdir().expect("tempdir");

        let tele_erl = r#"
-module(poly_beam_tele_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, fresh) ->
    {ok, #{total => 0, blob => <<>>, writes => 0}};
activate(_Id, {snapshot, S}) ->
    {ok, S}.

handle_call({write_blob, Delta, Bytes}, _From, #{total := T, writes := W} = S) ->
    Blob = binary:copy(<<16#AB>>, Bytes),
    S1 = S#{total := T + Delta, blob := Blob, writes := W + 1},
    {reply, {ok, T + Delta, byte_size(Blob), W + 1, node()}, S1};
handle_call(inspect_on_node, _From, #{total := T, blob := B, writes := W} = S) ->
    %% The blob arrives byte for byte, not only at its length.
    B = binary:copy(<<16#AB>>, byte_size(B)),
    {reply, {ok, T, byte_size(B), W, node()}, S}.
"#;

        let cons_erl = r#"
-module(poly_beam_cons_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, passivate/1]).

activate(_Id, fresh) ->
    {ok, 0};
activate(_Id, {snapshot, S}) ->
    {ok, S}.

handle_call({add_fenced, N}, _From, S) ->
    ok = dreamvm_grain:persist(S + N),
    {reply, {ok, S + N}, S + N};
handle_call(read, _From, S) ->
    {reply, {ok, S}, S}.

passivate(S) ->
    persistent_term:put(zombie_cons_passivated, true),
    {ok, S}.
"#;

        let avail_no_merge_erl = r#"
-module(poly_beam_invalid_avail).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, _R) -> {ok, 0}.
handle_call(_Req, _From, S) -> {reply, S, S}.
"#;

        let avail_erl = r#"
-module(poly_beam_avail_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, merge/3]).

activate(_Id, fresh) ->
    {ok, #{sum => 0, merged_nodes => []}};
activate(_Id, {snapshot, S}) ->
    {ok, S}.

handle_call({add, N}, _From, #{sum := Sum} = S) ->
    S1 = S#{sum := Sum + N},
    {reply, {ok, Sum + N}, S1};
handle_call(read, _From, S) ->
    {reply, S, S}.

merge(#{sum := WSum, merged_nodes := WNodes} = Winner, #{sum := BSum}, #{node_name := BNode}) ->
    {ok, Winner#{sum := WSum + BSum, merged_nodes := WNodes ++ [BNode]}}.
"#;

        let setup_erl = r#"
-module(poly_cluster_setup).
-export([register_all/0, check_missing_merge/0, drain_to/1, grain_pid/2, await_exit/1]).

register_all() ->
    persistent_term:put(zombie_cons_passivated, false),
    ok = 'Elixir.PolyElixirTaxGrain':register_grain(),
    ok = dreamvm_grain:register_type(poly_beam_tele_grain, #{durability => snapshot}),
    ok = dreamvm_grain:register_type(poly_beam_cons_grain, #{
        durability => snapshot,
        partition => {consistency, 120}
    }),
    ok = dreamvm_grain:register_type(poly_beam_avail_grain, #{
        durability => journal,
        partition => availability
    }),
    ok.

check_missing_merge() ->
    {error, missing_merge_handler} =
        dreamvm_grain:register_type(poly_beam_invalid_avail, #{partition => availability}),
    ok.

drain_to(TargetNodeAtom) ->
    dreamvm_grain:drain(TargetNodeAtom).

grain_pid(Type, Id) ->
    maps:get(pid, dreamvm_grain:info({Type, Id})).

await_exit(Pid) ->
    Ref = erlang:monitor(process, Pid),
    receive {'DOWN', Ref, process, Pid, _} -> ok after 2000 -> still_running end.
"#;

        let ebin = compile_erl_batch(
            tmp.path(),
            &[
                ("poly_beam_tele_grain", tele_erl),
                ("poly_beam_cons_grain", cons_erl),
                ("poly_beam_invalid_avail", avail_no_merge_erl),
                ("poly_beam_avail_grain", avail_erl),
                ("poly_cluster_setup", setup_erl),
            ],
        );

        let elixir_src = r#"
defmodule PolyElixirTaxGrain do
  use DreamVM.Grain,
    mode: :single,
    durability: :snapshot,
    reentrancy: :call_chain

  @impl true
  def activate(_id, :fresh), do: {:ok, 12}
  def activate(_id, {:snapshot, rate}), do: {:ok, rate}

  @impl true
  def handle_call({:compute_and_discount, rust_order_id}, _from, rate) do
    _ = DreamVM.Grain.call({:poly_elixir_hook_counter, "hits"}, 1)
    130 = DreamVM.Grain.call({:poly_rust_order, rust_order_id}, {:apply_discount, 20})
    {:reply, rate, rate}
  end
end
"#;
        let elx = compile_elixir_file(tmp.path(), &ebin, "poly_elixir_tax_grain", elixir_src);

        ELIXIR_BOUNCE_CALLS.store(0, Ordering::SeqCst);

        let epmd_lease = EpmdLease::start(
            EpmdStrategy::Private,
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        )
        .await
        .expect("isolated EPMD");
        let epmd_addr = epmd_lease.address();
        let cookie = "polyglot-s6c-cluster-cookie";

        let n1 = NodeName::parse("poly_n1@127.0.0.1").unwrap();
        let n2 = NodeName::parse("poly_n2@127.0.0.1").unwrap();
        let n3 = NodeName::parse("poly_n3@127.0.0.1").unwrap();
        let voters = [n1.clone(), n2.clone(), n3.clone()];

        let vm1 = NamedVm::start(
            build_polyglot_vm_config(&otp, &elx, &ebin),
            NamedNodeConfig::new(n1.clone(), cookie).epmd(EpmdStrategy::External, epmd_addr),
        )
        .await
        .expect("start vm1");
        let vm2 = NamedVm::start(
            build_polyglot_vm_config(&otp, &elx, &ebin),
            NamedNodeConfig::new(n2.clone(), cookie).epmd(EpmdStrategy::External, epmd_addr),
        )
        .await
        .expect("start vm2");
        let vm3 = NamedVm::start(
            build_polyglot_vm_config(&otp, &elx, &ebin),
            NamedNodeConfig::new(n3.clone(), cookie).epmd(EpmdStrategy::External, epmd_addr),
        )
        .await
        .expect("start vm3");

        assert!(vm1.connect(&n2).await.unwrap());
        assert!(vm1.connect(&n3).await.unwrap());
        assert!(vm2.connect(&n3).await.unwrap());

        let shared_store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
        let timeout = Duration::from_secs(10);

        for m in [&vm1, &vm2, &vm3] {
            m.node()
                .grain_host()
                .set_default_store(Arc::clone(&shared_store));
            m.node()
                .grain_host()
                .register_grain::<PolyRustOrderGrain>(Arc::clone(&shared_store))
                .unwrap();
            m.node()
                .grain_host()
                .register_grain::<ElixirCounterHookGrain>(Arc::clone(&shared_store))
                .unwrap();
            let ok_reg: Atom = m
                .node()
                .eval(
                    "poly_cluster_setup",
                    "register_all",
                    Vec::<i64>::new(),
                    timeout,
                )
                .await
                .expect("register_all on member");
            assert_eq!(ok_reg.as_str(), "ok");
            m.node()
                .enable_grain_cluster(Arc::clone(m.core_node()), voters.iter().cloned())
                .await
                .expect("enable_grain_cluster");
        }
        for m in [&vm1, &vm2, &vm3] {
            let _ = m.node().grain_host().refresh_connected_ring_members().await;
        }
        assert_full_ring(&[&vm1, &vm2, &vm3]);

        // Focused discovery check: `refresh_connected_ring_members` must probe
        // every peer concurrently, so both mute peers' `Hello` requests are in
        // flight before either times out. A serial loop answers or times out
        // one peer before it even sends to the next and can never hold two
        // unanswered requests, and short-lived lease renewals cannot sustain
        // two pending requests across spaced samples.
        let mute1 = NodeName::parse("poly_mute1@127.0.0.1").unwrap();
        let mute2 = NodeName::parse("poly_mute2@127.0.0.1").unwrap();
        let mute_vm = |name: &NodeName| {
            NamedVm::start(
                VmConfig::new().library_dir(otp.root().join("lib")),
                NamedNodeConfig::new(name.clone(), cookie).epmd(EpmdStrategy::External, epmd_addr),
            )
        };
        let mutes = [
            mute_vm(&mute1).await.expect("start mute peer 1"),
            mute_vm(&mute2).await.expect("start mute peer 2"),
        ];
        assert!(vm1.connect(&mute1).await.unwrap());
        assert!(vm1.connect(&mute2).await.unwrap());
        {
            let host = vm1.node().grain_host();
            let refresh = tokio::spawn({
                let host = Arc::clone(&host);
                async move {
                    host.refresh_connected_ring_members().await;
                }
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut sustained = 0;
            while std::time::Instant::now() < deadline {
                if host.pending_cluster_rpc_count() >= 2 {
                    sustained += 1;
                    if sustained == 4 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                } else {
                    sustained = 0;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
            assert_eq!(
                sustained, 4,
                "both mute peers' Hello requests must be in flight together for the \
                 whole discovery window; a serial loop cannot hold two unanswered \
                 requests"
            );
            refresh.await.expect("the refresh round finishes");
            // The mute peers only serve this check; stop them so later
            // discovery rounds do not wait out their 750 ms Hello timeouts.
            drop(mutes);
        }

        // Verify `Availability` without `merge/3` rejects registration cleanly!
        let ok_merge_chk: Atom = vm1
            .node()
            .eval(
                "poly_cluster_setup",
                "check_missing_merge",
                Vec::<i64>::new(),
                timeout,
            )
            .await
            .expect("check_missing_merge");
        assert_eq!(ok_merge_chk.as_str(), "ok");

        let ring = vm1
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();
        let find_key_for = |gt: &'static str, target: &NodeName| -> String {
            (0..600)
                .map(|i| format!("k-{gt}-{i}"))
                .find(|cand| {
                    let gk = GrainKey::from_static(gt, cand);
                    ring.owner_for(&gk).unwrap().node == *target
                })
                .expect("key on target node")
        };

        // --------------------------------------------------------------------
        // A. Polyglot Cross-Node `Rust (n1) -> Elixir (n2) -> Rust (n1)`
        //    `CallChain` Reentrancy + `Journal` Crash Replay!
        // --------------------------------------------------------------------
        let rust_k_n1 = find_key_for("poly_rust_order", &n1);
        let elx_k_n2 = find_key_for("Elixir.PolyElixirTaxGrain", &n2);

        let rust_ref = vm1
            .node()
            .grain_host()
            .grain::<PolyRustOrderGrain>(&rust_k_n1)
            .unwrap();
        let total: i64 = rust_ref
            .call(
                PolyOrderCall::CheckoutViaElixir {
                    elixir_id: elx_k_n2.clone(),
                },
                Duration::from_secs(5),
            )
            .await
            .expect("Rust(n1) -> Elixir(n2) -> Rust(n1) CallChain");
        // (100 + 50 - 20) + 12 = 142!
        assert_eq!(total, 142);
        assert_eq!(ELIXIR_BOUNCE_CALLS.load(Ordering::SeqCst), 1);

        // Crash Rust grain on `n1` (`evict_without_passivate_blocking`) and wake from WAL:
        // `Elixir.PolyElixirTaxGrain` on `n2` MUST NOT be re-invoked during replay!
        vm1.node()
            .grain_host()
            .evict_without_passivate_blocking(
                &GrainKey::from_static("poly_rust_order", &rust_k_n1),
                Duration::from_secs(2),
            )
            .expect("evict");
        let recovered_total = rust_ref
            .call(PolyOrderCall::ReadTotal, Duration::from_secs(5))
            .await
            .expect("recover Rust order grain");
        assert_eq!(recovered_total, 142);
        assert_eq!(
            ELIXIR_BOUNCE_CALLS.load(Ordering::SeqCst),
            1,
            "outbound polyglot Elixir call must replay from EffectCompletion without re-invoking peer"
        );

        // --------------------------------------------------------------------
        // A2. A handoff's pre-flush drain is bounded by the mailbox snapshot it
        //     captures when it starts: source-side casts admitted while the
        //     drain runs stay in the FIFO tail, so casts flowing through the
        //     move neither stall it nor lose their order. The moved activation
        //     answers with the recovered total once the stream has drained.
        // --------------------------------------------------------------------
        let rust_key = GrainKey::from_static("poly_rust_order", &rust_k_n1);
        let casting = {
            let host = vm1.node().grain_host();
            let id = rust_k_n1.clone();
            tokio::spawn(async move {
                for _ in 0..3_000 {
                    if host
                        .cast_dynamic_grain::<String, ()>("poly_rust_order", &id, &())
                        .is_err()
                    {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
        };
        let moved = tokio::time::timeout(
            Duration::from_secs(30),
            vm1.node().grain_host().migrate_grain_to(&rust_key, &n2),
        )
        .await
        .expect("the move must finish while source-side casts keep flowing")
        .expect("migrate poly_rust_order to n2");
        assert_eq!(moved.node.as_str(), n2.as_str());
        casting.await.expect("the cast stream ends");
        // The moved activation still answers, and the cast stream that raced
        // the drain arrives behind it without wedging either node.
        let after_move: i64 = vm1
            .node()
            .grain_host()
            .call_dynamic_grain::<String, _, i64>(
                "poly_rust_order",
                &rust_k_n1,
                &PolyOrderCall::ReadTotal,
            )
            .await
            .expect("the moved grain answers");
        assert_eq!(after_move, 142, "the moved grain kept its recovered total");

        // --------------------------------------------------------------------
        // B. Live BEAM Grain Teleportation (`TeleportOnly` & `dreamvm_grain:drain/1`)
        //    + `GrainMoved` Redirection + Preserved `RequestId` Deduplication!
        // --------------------------------------------------------------------
        let tele_id = find_key_for("poly_beam_tele_grain", &n1);
        let dedup_req_id = RequestId(777_001);

        // Call `tele_id` from `vm3` (caches `n1` in `vm3`'s directory!) with `72 KiB` state (> 64 KiB chunk!).
        let (ok_tag, t1, sz1, w1, host1): (Atom, i64, i64, i64, Atom) = vm3
            .node()
            .grain_host()
            .call_dynamic_grain_with_id::<String, _, _>(
                "poly_beam_tele_grain",
                &tele_id,
                dedup_req_id,
                &(Atom::known("write_blob"), 35_i64, 72 * 1024_i64),
            )
            .await
            .expect("initial write_blob on n1 from n3");
        assert_eq!(ok_tag.as_str(), "ok");
        assert_eq!(
            (t1, sz1, w1, host1.as_str()),
            (35, 72 * 1024, 1, n1.as_str())
        );

        // Drain local grains on `vm1` to `n2` via `dreamvm_grain:drain/1`!
        let (drain_ok, drained_count): (Atom, u64) = vm1
            .node()
            .eval(
                "poly_cluster_setup",
                "drain_to",
                vec![OwnedTerm::encode(&n2.as_atom()).unwrap()],
                timeout,
            )
            .await
            .expect("dreamvm_grain:drain(n2)");
        assert_eq!(drain_ok.as_str(), "ok");
        assert!(drained_count >= 1);
        assert_eq!(
            vm1.node().grain_info().active_grains,
            0,
            "source node vm1 must have 0 resident grains after drain_to(n2)"
        );

        // The grain now lives on `vm2`: a call from `vm3` resolves it there,
        // whether through `vm1`'s `GrainMoved` hint or through the arbiter's
        // owner routing, and answers with `vm2` as its host.
        let (ok_tag2, t2, sz2, w2, host2): (Atom, i64, i64, i64, Atom) = vm3
            .node()
            .grain_host()
            .call_dynamic_grain::<String, _, _>(
                "poly_beam_tele_grain",
                &tele_id,
                &Atom::known("inspect_on_node"),
            )
            .await
            .expect("inspect after live BEAM grain teleportation");
        assert_eq!(
            (ok_tag2.as_str(), t2, sz2, w2, host2.as_str()),
            ("ok", 35, 72 * 1024, 1, n2.as_str())
        );

        // Retrying `dedup_req_id` on migrated `vm2` hits preserved `dedup_entries` (`writes` stays `1`)!
        let dedup_reply: (Atom, i64, i64, i64, Atom) = vm3
            .node()
            .grain_host()
            .call_dynamic_grain_with_id::<String, _, _>(
                "poly_beam_tele_grain",
                &tele_id,
                dedup_req_id,
                &(Atom::known("write_blob"), 999_i64, 8_i64),
            )
            .await
            .expect("dedup hit after BEAM grain teleport");
        assert_eq!(dedup_reply, (ok_tag, t1, sz1, w1, host1));

        // The migration stored the durable grain's snapshot with its portable lane, so
        // recovery under other code still finds a state to upcast.
        let stored = shared_store
            .fence_bump_and_load(&GrainKey::from_static("poly_beam_tele_grain", &tele_id), 1)
            .expect("load migrated record")
            .snapshot
            .expect("migrated snapshot");
        let lanes = dreamvm_core_heap::grain_snap::inspect_grain_snapshot_v1(&stored.bytes)
            .expect("snapshot header")
            .flags;
        assert_ne!(
            lanes & dreamvm_core_heap::grain_snap::FLAG_HAS_PORTABLE_ETF,
            0,
            "the stored snapshot lacks its portable lane"
        );

        // --------------------------------------------------------------------
        // C. Zombie `StaleEpoch` Kill on BEAM Grain (`passivate/1` NOT Called!)
        // --------------------------------------------------------------------
        let z_id = find_key_for("poly_beam_cons_grain", &n1);
        let z_key = GrainKey::from_static("poly_beam_cons_grain", &z_id);
        let (_, z_v1): (Atom, i64) = vm1
            .node()
            .grain_host()
            .call_dynamic_grain::<String, _, _>(
                "poly_beam_cons_grain",
                &z_id,
                &(Atom::known("add_fenced"), 10_i64),
            )
            .await
            .expect("activate cons grain on n1");
        assert_eq!(z_v1, 10);

        let z_pid: OwnedTerm = vm1
            .node()
            .eval(
                "poly_cluster_setup",
                "grain_pid",
                vec![
                    OwnedTerm::encode(&Atom::known("poly_beam_cons_grain")).unwrap(),
                    OwnedTerm::encode(&z_id).unwrap(),
                ],
                timeout,
            )
            .await
            .expect("zombie grain pid");
        let kills_before = vm1.node().grain_info().stale_epoch_kills;
        let _ = shared_store.fence_bump_and_load(&z_key, 999_999).unwrap();
        let z_err = vm1
            .node()
            .grain_host()
            .call_dynamic_grain::<String, _, (Atom, i64)>(
                "poly_beam_cons_grain",
                &z_id,
                &(Atom::known("add_fenced"), 5_i64),
            )
            .await
            .expect_err("stale epoch write must kill zombie BEAM grain");
        assert!(
            matches!(z_err, GrainError::StaleEpoch(_)),
            "expected StaleEpoch, got {z_err:?}"
        );
        assert!(vm1.node().grain_info().stale_epoch_kills > kills_before);
        // The killed activation's process has exited, so its passivate/1 can no longer run.
        let z_exit: Atom = vm1
            .node()
            .eval("poly_cluster_setup", "await_exit", vec![z_pid], timeout)
            .await
            .expect("await the zombie's exit");
        assert_eq!(z_exit.as_str(), "ok");
        let z_passivated: bool = vm1
            .node()
            .eval(
                "persistent_term",
                "get",
                vec![OwnedTerm::encode(&Atom::known("zombie_cons_passivated")).unwrap()],
                timeout,
            )
            .await
            .unwrap();
        assert!(
            !z_passivated,
            "zombie-killed BEAM grain must NEVER run passivate/1"
        );

        // --------------------------------------------------------------------
        // D. `Consistency` (`lease_ttl => 120ms`) Renewal vs Partition Fencing
        //    & `Availability` Minority Branch + `merge/3` Reconciliation!
        // --------------------------------------------------------------------
        let cons_id = (0..600)
            .map(|i| format!("cons-live-{i}"))
            .find(|cand| {
                ring.owner_for(&GrainKey::from_static("poly_beam_cons_grain", cand))
                    .unwrap()
                    .node
                    == n1
            })
            .unwrap();
        let avail_id = find_key_for("poly_beam_avail_grain", &n1);
        let avail_key = GrainKey::from_static("poly_beam_avail_grain", &avail_id);

        let (_, c1): (Atom, i64) = vm1
            .node()
            .grain_host()
            .call_dynamic_grain::<String, _, _>(
                "poly_beam_cons_grain",
                &cons_id,
                &(Atom::known("add_fenced"), 20_i64),
            )
            .await
            .expect("cons initial write");
        assert_eq!(c1, 20);

        let (_, a1): (Atom, i64) = vm1
            .node()
            .grain_host()
            .call_dynamic_grain::<String, _, _>(
                "poly_beam_avail_grain",
                &avail_id,
                &(Atom::known("add"), 100_i64),
            )
            .await
            .expect("avail initial majority write");
        assert_eq!(a1, 100);

        // Sleep `300ms` (`> 2 * 120ms` lease_ttl) while healthy -> `Consistency` call still succeeds!
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (_, c2): (Atom, i64) = vm1
            .node()
            .grain_host()
            .call_dynamic_grain::<String, _, _>(
                "poly_beam_cons_grain",
                &cons_id,
                &(Atom::known("add_fenced"), 5_i64),
            )
            .await
            .expect("cons write after > 2 * lease_ttl");
        assert_eq!(c2, 25);

        // Partition `vm1` from majority (`vm2` & `vm3`) and wait `200ms` (`> 120ms` lease_ttl):
        vm1.core_node().drop_messages(&n2, usize::MAX);
        vm1.core_node().drop_messages(&n3, usize::MAX);
        vm2.core_node().drop_messages(&n1, usize::MAX);
        vm3.core_node().drop_messages(&n1, usize::MAX);
        tokio::time::sleep(Duration::from_millis(200)).await;

        let part_cons_err = vm1
            .node()
            .grain_host()
            .call_dynamic_grain::<String, _, (Atom, i64)>(
                "poly_beam_cons_grain",
                &cons_id,
                &(Atom::known("add_fenced"), 1_i64),
            )
            .await
            .expect_err("Consistency BEAM grain must halt in minority partition");
        assert!(
            matches!(
                part_cons_err,
                GrainError::LeaseExpired | GrainError::MinorityPartition
            ),
            "expected LeaseExpired or MinorityPartition, got {part_cons_err:?}"
        );

        // Meanwhile `Availability` BEAM grain on isolated `vm1` continues serving minority branch
        // writes. Its branch starts fresh, holding only what happened while cut off.
        let (_, avail_branch_v): (Atom, i64) = vm1
            .node()
            .grain_host()
            .call_dynamic_grain::<String, _, _>(
                "poly_beam_avail_grain",
                &avail_id,
                &(Atom::known("add"), 45_i64),
            )
            .await
            .expect("Availability BEAM grain must serve minority branch write");
        assert_eq!(avail_branch_v, 45);
        assert_eq!(shared_store.list_branches(&avail_key).unwrap().len(), 1);

        // Heal the partition: once `vm1`'s quorum lease renews, it merges the branch it wrote
        // into the main copy still running on it, with `merge/3`, without activating it again.
        let activations = vm1.node().grain_info().total_activations;
        vm1.core_node().clear_link_fault(&n2);
        vm1.core_node().clear_link_fault(&n3);
        vm2.core_node().clear_link_fault(&n1);
        vm3.core_node().clear_link_fault(&n1);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !shared_store.list_branches(&avail_key).unwrap().is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "the healed node never merged its branch"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(vm1.node().grain_info().total_activations, activations);
        let merged_map: std::collections::BTreeMap<Atom, OwnedTerm> = vm1
            .node()
            .grain_host()
            .call_dynamic_grain::<String, _, _>(
                "poly_beam_avail_grain",
                &avail_id,
                &Atom::known("read"),
            )
            .await
            .expect("read the merged Availability BEAM grain");
        let merged_sum: i64 = merged_map
            .get(&Atom::known("sum"))
            .unwrap()
            .decode()
            .unwrap();
        // Main copy `100` + minority branch `45` folded via `merge/3` (`WSum + BSum`) = `145`.
        assert_eq!(merged_sum, 145);
        let merged_nodes: Vec<String> = merged_map
            .get(&Atom::known("merged_nodes"))
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(
            merged_nodes,
            vec![n1.as_str().to_owned()],
            "the merge must record the branch's origin node"
        );
        assert!(shared_store.list_branches(&avail_key).unwrap().is_empty());

        // --------------------------------------------------------------------
        // E. Rapid Same-Name `(NodeName, creation)` Node Restart (`poly_n3@127.0.0.1`)!
        // --------------------------------------------------------------------
        let old_n3_creation = vm3.creation();
        assert_eq!(vm3.stop().await.unwrap(), ShutdownOutcome::Drained);

        let vm3_reborn = NamedVm::start(
            build_polyglot_vm_config(&otp, &elx, &ebin),
            NamedNodeConfig::new(n3.clone(), cookie).epmd(EpmdStrategy::External, epmd_addr),
        )
        .await
        .expect("restart same-name vm3_reborn");
        assert!(
            vm3_reborn.creation() != old_n3_creation,
            "restarted node with same NodeName must receive distinct creation"
        );
        assert!(vm3_reborn.connect(&n1).await.unwrap());
        assert!(vm3_reborn.connect(&n2).await.unwrap());

        vm3_reborn
            .node()
            .grain_host()
            .set_default_store(Arc::clone(&shared_store));
        let ok_reborn_reg: Atom = vm3_reborn
            .node()
            .eval(
                "poly_cluster_setup",
                "register_all",
                Vec::<i64>::new(),
                timeout,
            )
            .await
            .expect("register_all on restarted vm3");
        assert_eq!(ok_reborn_reg.as_str(), "ok");
        vm3_reborn
            .node()
            .enable_grain_cluster(Arc::clone(vm3_reborn.core_node()), voters.iter().cloned())
            .await
            .unwrap();

        for m in [&vm1, &vm2, &vm3_reborn] {
            let _ = m.node().grain_host().refresh_connected_ring_members().await;
        }
        assert_full_ring(&[&vm1, &vm2, &vm3_reborn]);

        // The ring routes to the restarted incarnation, not just to its node name.
        let reborn_creation = vm3_reborn.creation();
        let reborn_key = (0..600)
            .map(|i| format!("reborn-{i}"))
            .find(|cand| {
                let ring = vm1
                    .node()
                    .grain_host()
                    .cluster_coordinator()
                    .unwrap()
                    .current_ring();
                let owner = ring
                    .owner_for(&GrainKey::from_static("poly_beam_tele_grain", cand))
                    .unwrap();
                owner.node == n3 && owner.creation == reborn_creation
            })
            .expect("a key owned by the restarted vm3 incarnation");
        let (_, rt, _, _, rhost): (Atom, i64, i64, i64, Atom) = vm1
            .node()
            .grain_host()
            .call_dynamic_grain::<String, _, _>(
                "poly_beam_tele_grain",
                &reborn_key,
                &(Atom::known("write_blob"), 88_i64, 64_i64),
            )
            .await
            .expect("route call from vm1 to restarted same-name vm3_reborn");
        assert_eq!((rt, rhost.as_str()), (88, n3.as_str()));

        assert_eq!(vm1.stop().await.unwrap(), ShutdownOutcome::Drained);
        assert_eq!(vm2.stop().await.unwrap(), ShutdownOutcome::Drained);
        assert_eq!(vm3_reborn.stop().await.unwrap(), ShutdownOutcome::Drained);
        drop(epmd_lease);
    }

    /// A merge that reaches an Erlang grain while it is held for a live handoff keeps its
    /// place among the moved calls: it runs on the target before the read queued after it,
    /// so the read sees the merged state.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_merge_keeps_its_place_in_a_live_beam_handoff() {
        use dreamvm_core_actor::grain::{
            BranchId, BranchMeta, BranchRecord, JournalRecord, JournalTurnKind,
        };
        use dreamvm_host_runtime::grain_host::encode_grain_bytes;

        let otp = OtpInstallation::discover().expect("pinned OTP");
        let tmp = tempfile::tempdir().expect("tempdir");
        let counter_erl = r#"
-module(handoff_merge_counter).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, merge/3]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call({add, N}, _From, S) -> {reply, S + N, S + N};
handle_call(get, _From, S) -> {reply, S};
handle_call(hold, _From, S) ->
    register(held_turn, self()),
    receive go -> ok after 5000 -> ok end,
    unregister(held_turn),
    {reply, S}.

merge(Main, Branch, _Meta) -> {ok, Main + Branch}.
"#;
        let driver_erl = r#"
-module(handoff_merge_driver).
-export([register/0, holding/0, release/0]).

register() ->
    dreamvm_grain:register_type(handoff_merge_counter, #{
        durability => snapshot,
        partition => availability
    }).
holding() -> whereis(held_turn) =/= undefined.
release() -> held_turn ! go, ok.
"#;
        let ebin = compile_erl_batch(
            tmp.path(),
            &[
                ("handoff_merge_counter", counter_erl),
                ("handoff_merge_driver", driver_erl),
            ],
        );
        let config = || {
            let mut cfg = VmConfig::new()
                .library_dir(otp.root().join("lib"))
                .library_dir(&ebin);
            for name in ["handoff_merge_counter", "handoff_merge_driver"] {
                cfg = cfg.with_beam_bytes(fs::read(ebin.join(format!("{name}.beam"))).unwrap());
            }
            cfg
        };

        let epmd_lease = EpmdLease::start(
            EpmdStrategy::Private,
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        )
        .await
        .expect("isolated EPMD");
        let epmd_addr = epmd_lease.address();
        let cookie = "handoff-merge-cookie";
        let n1 = NodeName::parse("handoff_merge_n1@127.0.0.1").unwrap();
        let n2 = NodeName::parse("handoff_merge_n2@127.0.0.1").unwrap();
        let voters = [n1.clone(), n2.clone()];
        let vm1 = NamedVm::start(
            config(),
            NamedNodeConfig::new(n1.clone(), cookie).epmd(EpmdStrategy::External, epmd_addr),
        )
        .await
        .expect("start vm1");
        let vm2 = NamedVm::start(
            config(),
            NamedNodeConfig::new(n2.clone(), cookie).epmd(EpmdStrategy::External, epmd_addr),
        )
        .await
        .expect("start vm2");
        assert!(vm1.connect(&n2).await.unwrap());

        let store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
        let timeout = Duration::from_secs(10);
        for m in [&vm1, &vm2] {
            m.node().grain_host().set_default_store(Arc::clone(&store));
            let registered: Atom = m
                .node()
                .eval(
                    "handoff_merge_driver",
                    "register",
                    Vec::<i64>::new(),
                    timeout,
                )
                .await
                .expect("register on member");
            assert_eq!(registered.as_str(), "ok");
            m.node()
                .enable_grain_cluster(Arc::clone(m.core_node()), voters.iter().cloned())
                .await
                .expect("enable_grain_cluster");
        }
        for m in [&vm1, &vm2] {
            let _ = m.node().grain_host().refresh_connected_ring_members().await;
        }
        let ring = vm1
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();
        let id = (0..600)
            .map(|i| format!("handoff-merge-{i}"))
            .find(|cand| {
                ring.owner_for(&GrainKey::from_static("handoff_merge_counter", cand))
                    .unwrap()
                    .node
                    == n1
            })
            .unwrap();
        let key = GrainKey::from_static("handoff_merge_counter", &id);
        let host1 = vm1.node().grain_host();
        let add = |n: i64| (Atom::known("add"), n);
        let started: i64 = host1
            .call_dynamic_grain::<String, _, _>("handoff_merge_counter", &id, &add(100))
            .await
            .expect("the main copy starts on n1");
        assert_eq!(started, 100);

        // A branch that recorded one `{add, 40}` call.
        let branch_id = BranchId(41);
        store
            .put_branch(
                &key,
                &BranchRecord {
                    branch_id,
                    origin_epoch: 0,
                    schema: 1,
                    snapshot: None,
                    journal_entries: vec![
                        JournalRecord::TurnStart {
                            turn_seq: 1,
                            schema: 1,
                            request_id: None,
                            kind: JournalTurnKind::Call,
                            payload: encode_grain_bytes(&add(40)).unwrap(),
                        },
                        JournalRecord::TurnCommit {
                            turn_seq: 1,
                            reply_bytes: encode_grain_bytes(&40_i64).unwrap(),
                        },
                    ],
                    meta: BranchMeta {
                        branch_id,
                        created_epoch_ms: 1,
                        node_name: "cut@127.0.0.1".into(),
                        creation: 1,
                    },
                },
            )
            .expect("branch");

        // A held turn keeps the grain from freezing for the move until it is released.
        let held = {
            let host = Arc::clone(&host1);
            let id = id.clone();
            tokio::spawn(async move {
                host.call_dynamic_grain::<String, _, i64>(
                    "handoff_merge_counter",
                    &id,
                    &Atom::known("hold"),
                )
                .await
            })
        };
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let holding: Atom = vm1
                .node()
                .eval(
                    "handoff_merge_driver",
                    "holding",
                    Vec::<i64>::new(),
                    timeout,
                )
                .await
                .expect("holding");
            if holding.as_str() == "true" {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the turn never held");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let migration = {
            let host = Arc::clone(&host1);
            let key = key.clone();
            let n2 = n2.clone();
            tokio::spawn(async move { host.migrate_grain_to(&key, &n2).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        let merge = {
            let host = Arc::clone(&host1);
            let key = key.clone();
            tokio::spawn(async move { host.reconcile_branches(&key).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        let read = {
            let host = Arc::clone(&host1);
            let id = id.clone();
            tokio::spawn(async move {
                host.call_dynamic_grain::<String, _, i64>(
                    "handoff_merge_counter",
                    &id,
                    &Atom::known("get"),
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        let released: Atom = vm1
            .node()
            .eval(
                "handoff_merge_driver",
                "release",
                Vec::<i64>::new(),
                timeout,
            )
            .await
            .expect("release");
        assert_eq!(released.as_str(), "ok");

        assert_eq!(held.await.unwrap(), Ok(100));
        let moved = migration.await.unwrap().expect("the grain moved");
        assert_eq!(moved.node, n2);
        assert_eq!(merge.await.unwrap(), Ok(1), "the merge ran on the target");
        assert_eq!(read.await.unwrap(), Ok(140), "the read ran after the merge");
        assert!(store.list_branches(&key).expect("branches").is_empty());

        assert_eq!(vm1.stop().await.unwrap(), ShutdownOutcome::Drained);
        assert_eq!(vm2.stop().await.unwrap(), ShutdownOutcome::Drained);
        drop(epmd_lease);
    }

    struct VolatileTally;

    impl GrainSpec for VolatileTally {
        const GRAIN_TYPE: &'static str = "volatile_rust_tally";
        const OPTIONS: GrainOptions = GrainOptions::single();

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(n: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|s| {
                *s += n;
                *s
            }))
        }
    }

    /// A Rust or Erlang grain without durability does not start on the node it moves to when
    /// that node's store cannot fence it, or that node knows a later activation: the move
    /// returns the error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_volatile_move_fails_when_the_target_cannot_fence_it() {
        use dreamvm_core_actor::grain::{
            FaultAction, FaultOp, GrainEpoch, GrainResidence, StorageError,
        };
        use dreamvm_core_word::RawWord;

        const _: () = assert!(matches!(
            VolatileTally::OPTIONS.durability,
            DurabilityMode::None
        ));
        let otp = OtpInstallation::discover().expect("pinned OTP");
        let tmp = tempfile::tempdir().expect("tempdir");
        let tally_erl = r#"
-module(volatile_beam_tally).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, register/0]).

register() -> dreamvm_grain:register_type(volatile_beam_tally, #{durability => none}).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(N, _From, S) -> {reply, S + N, S + N}.
"#;
        let ebin = compile_erl_batch(tmp.path(), &[("volatile_beam_tally", tally_erl)]);
        let config = || {
            VmConfig::new()
                .library_dir(otp.root().join("lib"))
                .library_dir(&ebin)
                .with_beam_bytes(fs::read(ebin.join("volatile_beam_tally.beam")).unwrap())
        };
        let epmd_lease = EpmdLease::start(
            EpmdStrategy::Private,
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        )
        .await
        .expect("isolated EPMD");
        let epmd_addr = epmd_lease.address();
        let n1 = NodeName::parse("volatile_fence_n1@127.0.0.1").unwrap();
        let n2 = NodeName::parse("volatile_fence_n2@127.0.0.1").unwrap();
        let start = |name: &NodeName| {
            NamedVm::start(
                config(),
                NamedNodeConfig::new(name.clone(), "volatile-fence-cookie")
                    .epmd(EpmdStrategy::External, epmd_addr),
            )
        };
        let vm1 = start(&n1).await.expect("start vm1");
        let vm2 = start(&n2).await.expect("start vm2");
        assert!(vm1.connect(&n2).await.unwrap());

        let store = Arc::new(InMemoryGrainStore::new());
        for m in [&vm1, &vm2] {
            let host = m.node().grain_host();
            host.set_default_store(store.clone());
            m.node()
                .register_grain::<VolatileTally>(store.clone())
                .expect("register Rust grain");
            let registered: Atom = m
                .node()
                .eval(
                    "volatile_beam_tally",
                    "register",
                    Vec::<i64>::new(),
                    Duration::from_secs(10),
                )
                .await
                .expect("register Erlang grain");
            assert_eq!(registered.as_str(), "ok");
            m.node()
                .enable_grain_cluster(Arc::clone(m.core_node()), [n1.clone(), n2.clone()])
                .await
                .expect("enable_grain_cluster");
        }
        for m in [&vm1, &vm2] {
            let _ = m.node().grain_host().refresh_connected_ring_members().await;
        }
        let host1 = vm1.node().grain_host();
        let host2 = vm2.node().grain_host();
        let ring = host1.cluster_coordinator().unwrap().current_ring();

        for grain_type in [VolatileTally::GRAIN_TYPE, "volatile_beam_tally"] {
            let id = (0..600)
                .map(|i| format!("volatile-{i}"))
                .find(|id| {
                    let key = GrainKey::from_static(grain_type, id);
                    ring.owner_for(&key).unwrap().node == n1
                })
                .expect("key owned by n1");
            let key = GrainKey::from_static(grain_type, &id);
            let add = async |n: i64| {
                host1
                    .call_dynamic_grain::<String, _, i64>(grain_type, &id, &n)
                    .await
            };
            assert_eq!(add(5).await, Ok(5));
            let fence = store.current_epoch(&key);
            let before = host2.info();

            store.faults().inject(
                Some(FaultOp::ClaimFence),
                Some(key.clone()),
                1,
                FaultAction::FailIo("no fence".into()),
            );
            assert_eq!(
                host1.migrate_grain_to(&key, &n2).await,
                Err(GrainError::Storage(StorageError::InjectedFault(
                    "no fence".into()
                ))),
                "{grain_type}"
            );
            let after = host2.info();
            assert_eq!(after.total_activations, before.total_activations);
            assert_eq!(after.active_grains, before.active_grains);
            assert_eq!(host2.directory().lookup(&key), None);
            assert_eq!(store.current_epoch(&key), fence);

            // The refused grain resumed on n1 with its state.
            assert_eq!(add(1).await, Ok(6), "{grain_type}");

            // Nor does it start where a later activation is known.
            let later = GrainResidence {
                pid: RawWord::local_pid(0, 0, 1),
                node_slot: 9,
                creation: 1,
                epoch: GrainEpoch(u64::MAX),
                schema: 1,
            };
            host2.directory().insert_or_adopt(key.clone(), later);
            assert_eq!(
                host1.migrate_grain_to(&key, &n2).await,
                Err(GrainError::HandoffFailed(
                    "the target node knows a later activation of the grain".into()
                )),
                "{grain_type}"
            );
            let after = host2.info();
            assert_eq!(after.total_activations, before.total_activations);
            assert_eq!(after.active_grains, before.active_grains);
            assert_eq!(host2.directory().lookup(&key), Some(later));
            host2.directory().invalidate(&key);

            assert_eq!(add(1).await, Ok(7), "{grain_type}");
            let moved = host1.migrate_grain_to(&key, &n2).await.expect("move");
            assert_eq!(moved.node, n2);
            assert_eq!(store.current_epoch(&key), moved.epoch.as_u64());
            assert_eq!(add(1).await, Ok(8), "{grain_type}");
        }

        assert_eq!(vm1.stop().await.unwrap(), ShutdownOutcome::Drained);
        assert_eq!(vm2.stop().await.unwrap(), ShutdownOutcome::Drained);
        drop(epmd_lease);
    }

    /// Who keeps an Erlang grain when its move or its process does not complete: a grain
    /// whose state cannot be packed keeps running on its node, a move whose caller stops
    /// waiting still finishes, a killed grain answers the call it was running, and a move the
    /// target refuses retires only its own directory entry.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn beam_grain_custody_through_failed_moves_and_kills() {
        use dreamvm_core_actor::grain::{GrainEpoch, GrainResidence};
        use dreamvm_core_word::RawWord;

        let otp = OtpInstallation::discover().expect("pinned OTP");
        let tmp = tempfile::tempdir().expect("tempdir");
        let grain_erl = r#"
-module(move_custody).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call({add, N}, _From, S) -> {reply, S + N, S + N};
handle_call(get, _From, S) when is_integer(S) -> {reply, S};
handle_call(with_fun, _From, S) -> {reply, ok, {S, fun() -> S end}};
handle_call(without_fun, _From, {S, _}) -> {reply, ok, S};
handle_call(hold, _From, S) ->
    register(held_turn, self()),
    receive go -> ok after 5000 -> ok end,
    unregister(held_turn),
    {reply, S}.
"#;
        let refused_erl = grain_erl
            .replace("move_custody", "move_refused")
            .replace("held_turn", "held_refused_turn");
        let driver_erl = r#"
-module(move_driver).
-export([register/0, register_refused/0, holding/1, release/1, kill/1, queue_get/1,
         queued_result/0]).

register() -> dreamvm_grain:register_type(move_custody, #{durability => none}).
register_refused() -> dreamvm_grain:register_type(move_refused, #{durability => none}).
holding(Name) -> whereis(Name) =/= undefined.
release(Name) -> Name ! go, ok.
queue_get(Id) ->
    Key = {move_custody, atom_to_binary(Id)},
    Pid = spawn(fun() ->
        persistent_term:put(move_queued_result, dreamvm_grain:call(Key, get, 10000))
    end),
    wait_waiting(Pid, 100000).
queued_result() ->
    case persistent_term:get(move_queued_result, pending) of
        pending -> pending;
        3 -> three;
        _ -> other
    end.
wait_waiting(Pid, 0) -> erlang:error({not_waiting, erlang:process_info(Pid, status)});
wait_waiting(Pid, N) ->
    case erlang:process_info(Pid, status) of
        {status, waiting} -> ok;
        _ -> erlang:yield(), wait_waiting(Pid, N - 1)
    end.
kill(Name) ->
    Pid = whereis(Name),
    Ref = erlang:monitor(process, Pid),
    exit(Pid, kill),
    receive {'DOWN', Ref, process, Pid, _} -> ok after 2000 -> still_running end.
"#;
        let ebin = compile_erl_batch(
            tmp.path(),
            &[
                ("move_custody", grain_erl),
                ("move_refused", &refused_erl),
                ("move_driver", driver_erl),
            ],
        );
        let config = || {
            let mut cfg = VmConfig::new()
                .library_dir(otp.root().join("lib"))
                .library_dir(&ebin);
            for name in ["move_custody", "move_refused", "move_driver"] {
                cfg = cfg.with_beam_bytes(fs::read(ebin.join(format!("{name}.beam"))).unwrap());
            }
            cfg
        };

        let epmd_lease = EpmdLease::start(
            EpmdStrategy::Private,
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        )
        .await
        .expect("isolated EPMD");
        let epmd_addr = epmd_lease.address();
        let cookie = "move-custody-cookie";
        let n1 = NodeName::parse("move_custody_n1@127.0.0.1").unwrap();
        let n2 = NodeName::parse("move_custody_n2@127.0.0.1").unwrap();
        let voters = [n1.clone(), n2.clone()];
        let vm1 = NamedVm::start(
            config(),
            NamedNodeConfig::new(n1.clone(), cookie).epmd(EpmdStrategy::External, epmd_addr),
        )
        .await
        .expect("start vm1");
        let vm2 = NamedVm::start(
            config(),
            NamedNodeConfig::new(n2.clone(), cookie).epmd(EpmdStrategy::External, epmd_addr),
        )
        .await
        .expect("start vm2");
        assert!(vm1.connect(&n2).await.unwrap());

        let timeout = Duration::from_secs(10);
        let eval = |vm: &NamedVm, fun: &'static str, args: Vec<Atom>| {
            let node = vm.node().clone();
            async move {
                let out: Atom = node
                    .eval("move_driver", fun, args, timeout)
                    .await
                    .expect("driver");
                out
            }
        };
        for m in [&vm1, &vm2] {
            assert_eq!(eval(m, "register", vec![]).await.as_str(), "ok");
            m.node()
                .enable_grain_cluster(Arc::clone(m.core_node()), voters.iter().cloned())
                .await
                .expect("enable_grain_cluster");
        }
        // Only n1 knows `move_refused`, so n2 refuses to take one.
        assert_eq!(eval(&vm1, "register_refused", vec![]).await.as_str(), "ok");
        for m in [&vm1, &vm2] {
            let _ = m.node().grain_host().refresh_connected_ring_members().await;
        }
        let ring = vm1
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();
        let on_n1 = |grain_type: &'static str| {
            (0..600)
                .map(|i| format!("move-{i}"))
                .filter(|cand| {
                    ring.owner_for(&GrainKey::from_static(grain_type, cand))
                        .unwrap()
                        .node
                        == n1
                })
                .take(4)
                .collect::<Vec<_>>()
        };
        let ids = on_n1("move_custody");
        let refused_id = on_n1("move_refused").remove(0);
        let host1 = vm1.node().grain_host();
        let call = |grain_type: &'static str, id: &str, req: (Atom, i64)| {
            let host = Arc::clone(&host1);
            let id = id.to_owned();
            async move {
                tokio::time::timeout(
                    Duration::from_secs(3),
                    host.call_dynamic_grain::<String, _, i64>(grain_type, &id, &req),
                )
                .await
                .expect("the call was answered")
            }
        };
        let atom_call = |grain_type: &'static str, id: &str, req: &'static str| {
            let host = Arc::clone(&host1);
            let id = id.to_owned();
            async move {
                tokio::time::timeout(
                    Duration::from_secs(3),
                    host.call_dynamic_grain::<String, _, Atom>(grain_type, &id, &Atom::known(req)),
                )
                .await
                .expect("the call was answered")
            }
        };
        let wait_holding = |vm: &NamedVm, name: &'static str| {
            let node = vm.node().clone();
            async move {
                let deadline = std::time::Instant::now() + timeout;
                loop {
                    let holding: Atom = node
                        .eval("move_driver", "holding", vec![Atom::known(name)], timeout)
                        .await
                        .expect("holding");
                    if holding.as_str() == "true" {
                        return;
                    }
                    assert!(std::time::Instant::now() < deadline, "{name} never held");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        };

        // A state holding a local fun cannot be packed: the move fails and the grain keeps
        // serving its state here.
        let fun_id = &ids[0];
        let fun_key = GrainKey::from_static("move_custody", fun_id);
        assert_eq!(
            call("move_custody", fun_id, (Atom::known("add"), 7)).await,
            Ok(7)
        );
        assert_eq!(
            atom_call("move_custody", fun_id, "with_fun")
                .await
                .map(|a| a.as_str().to_owned()),
            Ok("ok".to_owned())
        );
        assert!(
            host1.migrate_grain_to(&fun_key, &n2).await.is_err(),
            "a fun in the state cannot move"
        );
        assert_eq!(
            atom_call("move_custody", fun_id, "without_fun")
                .await
                .map(|a| a.as_str().to_owned()),
            Ok("ok".to_owned())
        );
        assert_eq!(
            call("move_custody", fun_id, (Atom::known("add"), 0)).await,
            Ok(7)
        );

        // A move started from a runtime that shuts down while the grain freezes still
        // installs the grain on the target, and the call queued behind the freeze is
        // answered there.
        let moved_id = &ids[1];
        let moved_key = GrainKey::from_static("move_custody", moved_id);
        assert_eq!(
            call("move_custody", moved_id, (Atom::known("add"), 3)).await,
            Ok(3)
        );
        let held = {
            let host = Arc::clone(&host1);
            let id = moved_id.clone();
            tokio::spawn(async move {
                host.call_dynamic_grain::<String, _, i64>("move_custody", &id, &Atom::known("hold"))
                    .await
            })
        };
        wait_holding(&vm1, "held_turn").await;
        {
            let host = Arc::clone(&host1);
            let key = moved_key.clone();
            let n2 = n2.clone();
            std::thread::spawn(move || {
                let caller = tokio::runtime::Runtime::new().expect("caller runtime");
                let _move = caller.spawn(async move { host.migrate_grain_to(&key, &n2).await });
                // Let the move ask the grain to freeze, which waits for the held turn.
                std::thread::sleep(Duration::from_millis(100));
                drop(caller);
            })
            .join()
            .expect("caller thread");
        }
        // Queued behind the freeze, so the move takes this call to the target.
        assert_eq!(
            eval(&vm1, "queue_get", vec![Atom::known(moved_id.as_str())])
                .await
                .as_str(),
            "ok"
        );
        assert_eq!(
            eval(&vm1, "release", vec![Atom::known("held_turn")])
                .await
                .as_str(),
            "ok"
        );
        assert_eq!(held.await.unwrap(), Ok(3));
        let deadline = std::time::Instant::now() + timeout;
        let queued = loop {
            let queued = eval(&vm1, "queued_result", vec![]).await;
            if queued.as_str() != "pending" {
                break queued;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the queued call waits"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(
            queued.as_str(),
            "three",
            "the target answered the queued call"
        );
        let n2_slot = ring
            .members()
            .iter()
            .find(|m| m.node == n2)
            .expect("n2 in the ring")
            .node_slot;
        while host1.directory().lookup(&moved_key).map(|r| r.node_slot) != Some(n2_slot) {
            assert!(
                std::time::Instant::now() < deadline,
                "n1 never routed the key to n2"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            call("move_custody", moved_id, (Atom::known("add"), 0)).await,
            Ok(3)
        );

        // A grain process killed during a call answers the call without waiting for a later
        // call to the key.
        let killed_id = &ids[2];
        assert_eq!(
            call("move_custody", killed_id, (Atom::known("add"), 2)).await,
            Ok(2)
        );
        let held = {
            let host = Arc::clone(&host1);
            let id = killed_id.clone();
            tokio::spawn(async move {
                host.call_dynamic_grain::<String, _, i64>("move_custody", &id, &Atom::known("hold"))
                    .await
            })
        };
        wait_holding(&vm1, "held_turn").await;
        assert_eq!(
            eval(&vm1, "kill", vec![Atom::known("held_turn")])
                .await
                .as_str(),
            "ok"
        );
        assert!(
            matches!(
                tokio::time::timeout(Duration::from_secs(3), held)
                    .await
                    .expect("the killed grain's call was answered")
                    .unwrap(),
                Err(GrainError::HandoffFailed(_))
            ),
            "the call the killed grain was running fails"
        );

        // A move that loses to a newer residence published while it ran leaves no record
        // here that would send callers to the grain's old target.
        let lost_id = &ids[3];
        let lost_key = GrainKey::from_static("move_custody", lost_id);
        assert_eq!(
            call("move_custody", lost_id, (Atom::known("add"), 4)).await,
            Ok(4)
        );
        let held = {
            let host = Arc::clone(&host1);
            let id = lost_id.clone();
            tokio::spawn(async move {
                host.call_dynamic_grain::<String, _, i64>("move_custody", &id, &Atom::known("hold"))
                    .await
            })
        };
        wait_holding(&vm1, "held_turn").await;
        let stubs = host1.info().forwarder_stubs;
        let moving = {
            let host = Arc::clone(&host1);
            let key = lost_key.clone();
            let n2 = n2.clone();
            tokio::spawn(async move { host.migrate_grain_to(&key, &n2).await })
        };
        let source = host1
            .directory()
            .lookup(&lost_key)
            .expect("the source's directory entry");
        let newest = GrainResidence {
            pid: RawWord::pid(1, 0),
            epoch: GrainEpoch(source.epoch.as_u64() + 1_000),
            ..source
        };
        host1.directory().insert_or_adopt(lost_key.clone(), newest);
        assert_eq!(
            eval(&vm1, "release", vec![Atom::known("held_turn")])
                .await
                .as_str(),
            "ok"
        );
        assert_eq!(held.await.unwrap(), Ok(4));
        assert!(moving.await.unwrap().is_ok(), "the move completed");
        assert_eq!(host1.directory().lookup(&lost_key), Some(newest));
        assert_eq!(
            host1.info().forwarder_stubs,
            stubs,
            "no record of the losing move"
        );

        // A refused move retires the source's directory entry, but not a newer one
        // published while the move waited.
        let refused_key = GrainKey::from_static("move_refused", &refused_id);
        assert_eq!(
            call("move_refused", &refused_id, (Atom::known("add"), 1)).await,
            Ok(1)
        );
        let held = {
            let host = Arc::clone(&host1);
            let id = refused_id.clone();
            tokio::spawn(async move {
                host.call_dynamic_grain::<String, _, i64>("move_refused", &id, &Atom::known("hold"))
                    .await
            })
        };
        wait_holding(&vm1, "held_refused_turn").await;
        let refused = {
            let host = Arc::clone(&host1);
            let key = refused_key.clone();
            let n2 = n2.clone();
            tokio::spawn(async move { host.migrate_grain_to(&key, &n2).await })
        };
        let source = host1
            .directory()
            .lookup(&refused_key)
            .expect("the source's directory entry");
        let newer = GrainResidence {
            pid: RawWord::pid(1, 0),
            epoch: GrainEpoch(source.epoch.as_u64() + 1),
            ..source
        };
        assert_eq!(
            host1
                .directory()
                .insert_or_adopt(refused_key.clone(), newer),
            newer
        );
        assert_eq!(
            eval(&vm1, "release", vec![Atom::known("held_refused_turn")])
                .await
                .as_str(),
            "ok"
        );
        assert_eq!(held.await.unwrap(), Ok(1));
        assert!(refused.await.unwrap().is_err(), "n2 does not know the type");
        assert_eq!(
            host1.directory().lookup(&refused_key),
            Some(newer),
            "the newer entry stays"
        );

        assert_eq!(vm1.stop().await.unwrap(), ShutdownOutcome::Drained);
        assert_eq!(vm2.stop().await.unwrap(), ShutdownOutcome::Drained);
        drop(epmd_lease);
    }
}

#[test]
fn beam_register_type_reuses_filesystem_store() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let source = r#"
-module(shared_wal_probe).
-export([check/2]).

check(Dir, Alias) ->
    Opts = #{module => ?MODULE, durability => snapshot, storage_dir => Dir},
    ok = dreamvm_grain:register_type(first_wal_type, Opts),
    ok = dreamvm_grain:register_type(first_wal_type, Opts),
    ok = dreamvm_grain:register_type(second_wal_type, Opts#{storage_dir := Alias}).
"#;
    let ebin = compile_erl_batch(tmp.path(), &[("shared_wal_probe", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let dir = tmp.path().join("wal");
    let alias = dir.join(".");
    let args = [dir, alias]
        .map(|path| Term::Binary(path.to_str().expect("UTF-8 path").as_bytes().to_vec()));
    let outcome = vm
        .run_scheduled_etf("shared_wal_probe", "check", &args)
        .expect("register shared WAL");
    assert!(
        matches!(outcome, ExecOutcome::Value(Term::Atom(ref atom)) if atom.as_str() == "ok"),
        "{outcome:?}"
    );
}

#[test]
fn beam_register_type_rejects_a_misdeclared_grain_options_callback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bad_erl = r#"
-module(bad_grain_options).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, '__grain_options__'/0]).

%% A non-map return is a misdeclaration, not an empty options map.
'__grain_options__'() -> not_a_map.

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.
handle_call(_Req, _From, S) -> {reply, S, S}.
"#;
    let probe_erl = r#"
-module(bad_grain_options_probe).
-export([check/0]).

check() ->
    try dreamvm_grain:register_type(bad_grain_options) of
        ok -> unexpected_ok
    catch
        error:{invalid_grain_options, bad_grain_options, not_a_map} -> ok
    end.
"#;
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("bad_grain_options", bad_erl),
            ("bad_grain_options_probe", probe_erl),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    assert_eval_ok(&mut vm, "bad_grain_options_probe", "check");
}

/// Schema 1 counts whole units; schema 2 counts hundredths.
const RW_ACCT_ERL: &str = r#"
-module(rw_acct).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, upcast/2, upcast_entry/2]).
-export([seed/0, upgrade/0, rewrite_fails/0, rewrite_ok/0, check/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

upcast(1, Units) -> {ok, Units * 100}.
upcast_entry(1, {add, N}) -> {ok, {add, N * 100}};
upcast_entry(1, checkpoint) -> {ok, checkpoint}.

handle_call({add, N}, _From, S) -> {reply, S + N, S + N};
handle_call(checkpoint, _From, S) ->
    ok = dreamvm_grain:persist(S),
    {reply, persisted, S};
handle_call(get, _From, S) -> {reply, S}.

seed() ->
    ok = dreamvm_grain:register_type(rw_acct, #{module => ?MODULE, durability => journal, schema => 1}),
    5 = dreamvm_grain:call({rw_acct, <<"a">>}, {add, 5}),
    persisted = dreamvm_grain:call({rw_acct, <<"a">>}, checkpoint),
    12 = dreamvm_grain:call({rw_acct, <<"a">>}, {add, 7}),
    ok.

upgrade() ->
    dreamvm_grain:register_type(rw_acct, #{module => ?MODULE, durability => journal, schema => 2}).

rewrite_fails() ->
    {error, _} = dreamvm_grain:rewrite(rw_acct),
    ok.

rewrite_ok() ->
    {ok, 1} = dreamvm_grain:rewrite(rw_acct),
    ok.

check() ->
    1200 = dreamvm_grain:call({rw_acct, <<"a">>}, get),
    ok.
"#;

#[test]
fn beam_rewrite_replaces_snapshot_and_journal_together() {
    use dreamvm_core_actor::grain::{FaultAction, FaultOp, GrainStorageAdapter, JournalRecord};

    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("rw_acct", RW_ACCT_ERL)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    host.set_default_store(store.clone());
    let key = GrainKey::from_static("rw_acct", "a");
    let schemas = || {
        let loaded = store.fence_bump_and_load(&key, 1).expect("load");
        let journal: Vec<u32> = loaded
            .journal
            .iter()
            .filter_map(|rec| match rec {
                JournalRecord::TurnStart { schema, .. } => Some(*schema),
                _ => None,
            })
            .collect();
        (loaded.snapshot.expect("snapshot").schema, journal)
    };

    assert_eval_ok(&mut vm, "rw_acct", "seed");
    host.evict_without_passivate_blocking(&key, Duration::from_secs(2))
        .expect("evict");
    assert_eval_ok(&mut vm, "rw_acct", "upgrade");

    // A failed rewrite write reports the error and leaves the schema 1 records in place.
    let fail = |op| {
        store.faults().inject(
            Some(op),
            Some(key.clone()),
            1,
            FaultAction::FailIo("write failed".into()),
        );
    };
    fail(FaultOp::ReplaceSnapshotAndJournal);
    assert_eval_ok(&mut vm, "rw_acct", "rewrite_fails");
    assert_eq!(schemas(), (1, vec![1]));

    // The rewrite never appends, so a failing append cannot strand pruned history.
    fail(FaultOp::AppendJournal);
    assert_eval_ok(&mut vm, "rw_acct", "rewrite_ok");
    store.faults().clear();
    assert_eq!(schemas(), (2, vec![2]));
    assert_eval_ok(&mut vm, "rw_acct", "check");
}

// ============================================================================
// Durable BEAM grain turns: reminder occurrences, failed passivation, replay
// ============================================================================

const REM_TWICE_ERL: &str = r#"
-module(rem_twice).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_reminder/2]).
-export([register/0, arm/0, arm_crashing/0, crashed/0, hits/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, N}) -> {ok, N}.

handle_call(arm, _From, N) ->
    Now = erlang:system_time(millisecond),
    {ok, _} = dreamvm_grain:schedule_reminder(tick, {repeating, Now, 1000}, tick),
    {reply, ok, N};
handle_call(hits, _From, N) -> {reply, N}.

handle_reminder(_Reminder, N) ->
    case persistent_term:get({?MODULE, crash_once}, false) of
        true ->
            persistent_term:put({?MODULE, crash_once}, false),
            exit(self(), kill);
        false ->
            {ok, N + 1}
    end.

register() -> dreamvm_grain:register_type(rem_twice, #{durability => journal}).

arm() ->
    ok = register(),
    dreamvm_grain:call({rem_twice, <<"r">>}, arm).

%% The first delivery in this VM stops after its turn started and before it commits.
arm_crashing() ->
    persistent_term:put({?MODULE, crash_once}, true),
    arm().

crashed() -> not persistent_term:get({?MODULE, crash_once}, false).

hits() -> dreamvm_grain:call({rem_twice, <<"r">>}, hits).
"#;

fn term_int(term: &Term) -> Option<i64> {
    match term {
        Term::SmallInteger(n) => Some(i64::from(*n)),
        Term::Integer(n) => Some(i64::from(*n)),
        _ => None,
    }
}

fn eval_int(vm: &mut VmIsolate, module: &str, func: &str) -> i64 {
    match vm
        .run_scheduled_etf(module, func, &[])
        .unwrap_or_else(|e| panic!("{module}:{func}/0 VM error: {e}"))
    {
        ExecOutcome::Value(ref term) if term_int(term).is_some() => term_int(term).unwrap(),
        other => panic!("expected an integer from {module}:{func}/0, got {other:?}"),
    }
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// Each occurrence of a repeating reminder runs its callback once: an occurrence whose turn
/// committed but whose acknowledgement failed is not run again after a restart.
#[test]
fn beam_repeating_reminder_runs_every_occurrence_once() {
    use dreamvm_core_actor::grain::{FaultAction, FaultOp};

    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("rem_twice", REM_TWICE_ERL)]);
    let store = Arc::new(InMemoryGrainStore::new());
    let key = GrainKey::from_static("rem_twice", "r");
    let start = |store: &Arc<InMemoryGrainStore>| {
        let vm = new_core_vm_with_ebin(&ebin, None);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        host.set_default_store(store.clone());
        (vm, host)
    };

    let (mut vm, host) = start(&store);
    assert_eval_ok(&mut vm, "rem_twice", "arm");
    let armed_at = now_epoch_ms();
    store.faults().inject(
        Some(FaultOp::AckReminder),
        Some(key.clone()),
        1,
        FaultAction::FailIo("acknowledgement failed".into()),
    );
    host.tick_due_reminders(armed_at + 100);
    assert_eq!(eval_int(&mut vm, "rem_twice", "hits"), 1);
    drop(host);
    drop(vm);

    // The restarted node loads the unacknowledged occurrence from storage and delivers it
    // again; the journal's commit makes that delivery a duplicate.
    let (mut vm, host) = start(&store);
    assert_eval_ok(&mut vm, "rem_twice", "register");
    assert_eq!(host.tick_due_reminders(armed_at + 200), 1);
    assert_eq!(
        eval_int(&mut vm, "rem_twice", "hits"),
        1,
        "redelivered occurrence"
    );

    assert_eq!(host.tick_due_reminders(armed_at + 1_200), 1);
    assert_eq!(
        eval_int(&mut vm, "rem_twice", "hits"),
        2,
        "second occurrence"
    );
}

/// A reminder turn interrupted before it committed resumes on the next activation, and the
/// redelivery of that same occurrence is acknowledged instead of running it a second time.
#[test]
fn beam_resumed_reminder_turn_is_not_redelivered() {
    use dreamvm_core_actor::grain::{GrainStorageAdapter, JournalRecord, JournalTurnKind};

    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("rem_twice", REM_TWICE_ERL)]);
    let store = Arc::new(InMemoryGrainStore::new());
    let start = |store: &Arc<InMemoryGrainStore>| {
        let vm = new_core_vm_with_ebin(&ebin, None);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        host.set_default_store(store.clone());
        (vm, host)
    };

    let (mut vm, host) = start(&store);
    assert_eval_ok(&mut vm, "rem_twice", "arm_crashing");
    let armed_at = now_epoch_ms();
    host.tick_due_reminders(armed_at + 100);
    // Wait until the delivery's turn started and stopped without committing.
    let crashed = (0..200).any(|_| {
        std::thread::sleep(Duration::from_millis(5));
        matches!(
            vm.run_scheduled_etf("rem_twice", "crashed", &[]),
            Ok(ExecOutcome::Value(Term::Atom(ref a))) if a.as_str() == "true"
        )
    });
    assert!(crashed, "the reminder turn never ran");
    drop(host);
    drop(vm);
    let key = GrainKey::from_static("rem_twice", "r");
    let journal = store.fence_bump_and_load(&key, 1).expect("load").journal;
    assert!(
        matches!(
            journal.last(),
            Some(JournalRecord::TurnStart {
                kind: JournalTurnKind::Reminder,
                ..
            })
        ),
        "{journal:?}"
    );

    let (mut vm, host) = start(&store);
    assert_eval_ok(&mut vm, "rem_twice", "register");
    assert_eq!(host.tick_due_reminders(armed_at + 200), 1);
    assert_eq!(eval_int(&mut vm, "rem_twice", "hits"), 1, "resumed once");

    assert_eq!(host.tick_due_reminders(armed_at + 1_200), 1);
    assert_eq!(
        eval_int(&mut vm, "rem_twice", "hits"),
        2,
        "second occurrence"
    );
}

const SNAP_KEEPER_ERL: &str = r#"
-module(snap_keeper).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, seed/0, get/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, N}) -> {ok, N}.

handle_call({add, N}, _From, S) -> {reply, S + N, S + N};
handle_call(get, _From, S) -> {reply, S}.

seed() ->
    ok = dreamvm_grain:register_type(snap_keeper, #{durability => snapshot}),
    5 = dreamvm_grain:call({snap_keeper, <<"k">>}, {add, 5}),
    ok.

get() -> dreamvm_grain:call({snap_keeper, <<"k">>}, get).
"#;

/// A passivation whose snapshot write fails reports the failure and keeps the grain, with
/// its unsaved state, running.
#[test]
fn beam_passivation_keeps_the_grain_when_its_snapshot_write_fails() {
    use dreamvm_core_actor::grain::{FaultAction, FaultOp, GrainStorageAdapter};

    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("snap_keeper", SNAP_KEEPER_ERL)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    host.set_default_store(store.clone());
    let key = GrainKey::from_static("snap_keeper", "k");
    let timeout = Duration::from_secs(2);

    assert_eval_ok(&mut vm, "snap_keeper", "seed");
    store.faults().inject(
        Some(FaultOp::PutSnapshot),
        Some(key.clone()),
        1,
        FaultAction::FailIo("snapshot write failed".into()),
    );
    assert!(host.passivate_grain_blocking(&key, timeout).is_err());
    assert_eq!(eval_int(&mut vm, "snap_keeper", "get"), 5, "still running");

    host.passivate_grain_blocking(&key, timeout)
        .expect("passivate after the store recovers");
    assert_eq!(eval_int(&mut vm, "snap_keeper", "get"), 5, "restored");

    // A fenced snapshot write reports the stale epoch instead of leaving the caller waiting.
    store
        .fence_bump_and_load(&key, 1)
        .expect("fence the activation");
    assert!(matches!(
        host.passivate_grain_blocking(&key, timeout),
        Err(GrainError::StaleEpoch(_))
    ));
}

const REFUSING_PASSIVATE_ERL: &str = r#"
-module(refusing_passivate).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, passivate/1, seed/0, get/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, N}) -> {ok, N}.

handle_call({add, N}, _From, S) -> {reply, S + N, S + N};
handle_call(get, _From, S) -> {reply, S}.

%% Refuses once, raises once, then saves the state.
passivate(S) ->
    case persistent_term:get(refusing_passivate_runs, 0) of
        0 -> persistent_term:put(refusing_passivate_runs, 1), {error, not_now};
        1 -> persistent_term:put(refusing_passivate_runs, 2), erlang:error(boom);
        _ -> {ok, S}
    end.

seed() ->
    ok = dreamvm_grain:register_type(refusing_passivate, #{durability => snapshot}),
    5 = dreamvm_grain:call({refusing_passivate, <<"k">>}, {add, 5}),
    ok.

get() -> dreamvm_grain:call({refusing_passivate, <<"k">>}, get).
"#;

/// A `passivate/1` callback that fails cancels the passivation: the request gets the
/// failure, and the grain keeps running with its state.
#[test]
fn beam_passivation_callback_failure_keeps_the_grain() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[("refusing_passivate", REFUSING_PASSIVATE_ERL)],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    host.set_default_store(store.clone());
    let key = GrainKey::from_static("refusing_passivate", "k");
    let timeout = Duration::from_secs(2);

    assert_eval_ok(&mut vm, "refusing_passivate", "seed");
    for expected in ["not_now", "boom"] {
        match host.passivate_grain_blocking(&key, timeout) {
            Err(GrainError::HandoffFailed(msg)) => assert!(msg.contains(expected), "{msg}"),
            other => panic!("passivation with a failing callback returned {other:?}"),
        }
        assert_eq!(
            eval_int(&mut vm, "refusing_passivate", "get"),
            5,
            "still running"
        );
    }

    host.passivate_grain_blocking(&key, timeout)
        .expect("passivate once the callback succeeds");
    assert_eq!(
        eval_int(&mut vm, "refusing_passivate", "get"),
        5,
        "restored"
    );
}

/// A passivation request whose turn fails while more mail waits holds until the grain is
/// idle: the queued turn runs, then the grain passivates.
#[test]
fn beam_passivation_request_waits_out_queued_mail() {
    let source = r#"
-module(busy_passivate).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, passivate/1, run/0]).

activate(_Id, _Restored) -> {ok, 0}.

handle_call({request_and_fail, Driver}, _From, _S) ->
    ok = dreamvm_grain:passivate(),
    Driver ! {holding, self()},
    receive go -> ok end,
    {error, boom};
handle_call(get, _From, S) ->
    {reply, S}.

passivate(S) ->
    persistent_term:put(busy_passivate_ran, true),
    {ok, S}.

run() ->
    ok = dreamvm_grain:register_type(busy_passivate, #{durability => none}),
    Self = self(),
    Key = {busy_passivate, <<"k">>},
    spawn(fun() -> Self ! {first, dreamvm_grain:call(Key, {request_and_fail, Self})} end),
    Grain = receive {holding, G} -> G after 2000 -> erlang:error(no_hold) end,
    Second = spawn(fun() -> Self ! {second, dreamvm_grain:call(Key, get)} end),
    ok = wait_waiting(Second, 10000),
    Grain ! go,
    {error, boom} = receive {first, R1} -> R1 after 2000 -> erlang:error(no_first) end,
    0 = receive {second, R2} -> R2 after 2000 -> erlang:error(no_second) end,
    wait_passivated(100).

wait_waiting(Pid, 0) -> erlang:error({not_waiting, erlang:process_info(Pid, status)});
wait_waiting(Pid, N) ->
    case erlang:process_info(Pid, status) of
        {status, waiting} -> ok;
        _ -> erlang:yield(), wait_waiting(Pid, N - 1)
    end.

wait_passivated(0) -> not_passivated;
wait_passivated(N) ->
    case persistent_term:get(busy_passivate_ran, false) of
        true -> ok;
        false -> timer:sleep(10), wait_passivated(N - 1)
    end.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("busy_passivate", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    assert_eval_ok(&mut vm, "busy_passivate", "run");
}

/// Evicting a BEAM grain succeeds only once its process has exited: a callback still
/// running holds the eviction until its deadline.
#[test]
fn beam_eviction_waits_for_the_grain_process_to_exit() {
    let source = r#"
-module(held_evict).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, hold/0, release/0]).

activate(_Id, _Restored) -> {ok, 0}.

handle_call({hold, Driver}, _From, S) ->
    Driver ! {holding, self()},
    receive go -> ok end,
    {reply, ok, S}.

hold() ->
    ok = dreamvm_grain:register_type(held_evict, #{durability => none}),
    Self = self(),
    spawn(fun() -> dreamvm_grain:call({held_evict, <<"k">>}, {hold, Self}) end),
    receive {holding, Grain} -> persistent_term:put(held_evict_pid, Grain) end,
    ok.

release() ->
    Grain = persistent_term:get(held_evict_pid),
    Ref = erlang:monitor(process, Grain),
    Grain ! go,
    receive {'DOWN', Ref, process, Grain, _} -> ok after 2000 -> still_running end.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("held_evict", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let key = GrainKey::from_static("held_evict", "k");

    assert_eval_ok(&mut vm, "held_evict", "hold");
    assert!(
        host.evict_without_passivate_blocking(&key, Duration::from_millis(200))
            .is_err(),
        "the eviction returned while the grain process still ran its callback"
    );
    // Once the callback returns, the evicted process exits instead of committing.
    assert_eval_ok(&mut vm, "held_evict", "release");
}

/// A grain process killed by another process does not leave its callers waiting: as soon as
/// it exits, the call it was running fails and is not retried and the call queued behind it
/// gets `grain_not_found`, with no later call or periodic check needed. A new activation
/// then serves the key.
#[test]
fn beam_killed_grain_answers_its_callers() {
    let source = r#"
-module(killed_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, run/0]).

activate(_Id, _Restored) -> {ok, 0}.

handle_call({hold, Driver}, _From, S) ->
    Driver ! {holding, self()},
    receive go -> ok end,
    {reply, ok, S + 1};
handle_call(get, _From, S) ->
    {reply, S}.

run() ->
    ok = dreamvm_grain:register_type(killed_grain, #{durability => none}),
    Self = self(),
    Key = {killed_grain, <<"k">>},
    spawn(fun() -> Self ! {first, dreamvm_grain:call(Key, {hold, Self}, 30000)} end),
    Grain = receive {holding, G} -> G after 2000 -> erlang:error(no_hold) end,
    Second = spawn(fun() -> Self ! {second, dreamvm_grain:call(Key, get, 30000)} end),
    ok = wait_waiting(Second, 10000),
    Ref = erlang:monitor(process, Grain),
    exit(Grain, kill),
    receive {'DOWN', Ref, process, Grain, killed} -> ok after 2000 -> erlang:error(alive) end,
    {error, {handoff_failed, _}} =
        receive {first, R1} -> R1 after 2000 -> erlang:error(first_waits) end,
    {error, grain_not_found} =
        receive {second, R2} -> R2 after 2000 -> erlang:error(second_waits) end,
    0 = dreamvm_grain:call(Key, get, 2000),
    ok.

wait_waiting(Pid, 0) -> erlang:error({not_waiting, erlang:process_info(Pid, status)});
wait_waiting(Pid, N) ->
    case erlang:process_info(Pid, status) of
        {status, waiting} -> ok;
        _ -> erlang:yield(), wait_waiting(Pid, N - 1)
    end.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("killed_grain", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    assert_eval_ok(&mut vm, "killed_grain", "run");
}

/// A freeze request that no move waits on leaves a grain serving: the call it drained from
/// the mailbox runs, against the state the grain had.
#[cfg(all(feature = "cluster", feature = "tokio"))]
#[test]
fn beam_unclaimed_freeze_keeps_the_grain_serving() {
    let source = r#"
-module(stray_freeze).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, run/0]).

activate(_Id, _Restored) -> {ok, 0}.

handle_call({add, N}, _From, S) -> {reply, S + N, S + N};
handle_call({hold, Driver}, _From, S) ->
    Driver ! {holding, self()},
    receive go -> ok end,
    {reply, S};
handle_call(get, _From, S) ->
    {reply, S}.

run() ->
    ok = dreamvm_grain:register_type(stray_freeze, #{durability => none}),
    Self = self(),
    Key = {stray_freeze, <<"k">>},
    5 = dreamvm_grain:call(Key, {add, 5}),
    spawn(fun() -> Self ! {held, dreamvm_grain:call(Key, {hold, Self}, 5000)} end),
    Grain = receive {holding, G} -> G after 2000 -> erlang:error(no_hold) end,
    Grain ! {'$dreamvm_grain_ctrl', {freeze_handoff, 987654321}},
    Queued = spawn(fun() -> Self ! {queued, dreamvm_grain:call(Key, get, 5000)} end),
    ok = wait_waiting(Queued, 10000),
    Grain ! go,
    5 = receive {held, R1} -> R1 after 2000 -> erlang:error(no_held) end,
    5 = receive {queued, R2} -> R2 after 2000 -> erlang:error(no_queued) end,
    5 = dreamvm_grain:call(Key, get),
    ok.

wait_waiting(Pid, 0) -> erlang:error({not_waiting, erlang:process_info(Pid, status)});
wait_waiting(Pid, N) ->
    case erlang:process_info(Pid, status) of
        {status, waiting} -> ok;
        _ -> erlang:yield(), wait_waiting(Pid, N - 1)
    end.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("stray_freeze", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    assert_eval_ok(&mut vm, "stray_freeze", "run");
}

/// A journaled turn is committed before the snapshot it asked for: when that snapshot fails,
/// the call still gets its reply, and the next commit writes the snapshot.
#[test]
fn beam_failed_snapshot_keeps_the_committed_reply() {
    use dreamvm_core_actor::grain::{FaultAction, FaultOp, GrainStorageAdapter};

    let source = r#"
-module(journal_persister).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, seed/0, add_and_persist/0, add/0]).

activate(_Id, _Restored) -> {ok, 0}.

handle_call({add, N, Persist}, _From, S) ->
    case Persist of
        true -> ok = dreamvm_grain:persist(S + N);
        false -> ok
    end,
    {reply, S + N, S + N}.

seed() -> dreamvm_grain:register_type(journal_persister, #{durability => journal}).
add_and_persist() ->
    5 = dreamvm_grain:call({journal_persister, <<"k">>}, {add, 5, true}),
    ok.
add() ->
    6 = dreamvm_grain:call({journal_persister, <<"k">>}, {add, 1, false}),
    ok.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("journal_persister", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    host.set_default_store(store.clone());
    let key = GrainKey::from_static("journal_persister", "k");

    assert_eval_ok(&mut vm, "journal_persister", "seed");
    store.faults().inject(
        Some(FaultOp::PutSnapshot),
        Some(key.clone()),
        1,
        FaultAction::FailIo("snapshot write failed".into()),
    );
    assert_eval_ok(&mut vm, "journal_persister", "add_and_persist");
    assert_eval_ok(&mut vm, "journal_persister", "add");
    let loaded = store.fence_bump_and_load(&key, 0).expect("load");
    assert_eq!(
        loaded.snapshot.map(|snap| snap.last_turn_seq),
        Some(2),
        "the second commit wrote the snapshot"
    );
}

/// A `passivate/1` callback that calls its own grain is refused at once instead of waiting
/// on its own passivation forever.
#[test]
fn beam_passivation_callback_calling_its_own_grain_is_refused() {
    let source = r#"
-module(self_calling_passivate).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, passivate/1, seed/0, result/0]).

activate(_Id, _Restored) -> {ok, 0}.

handle_call(get, _From, S) -> {reply, S}.

passivate(S) ->
    R = dreamvm_grain:call({self_calling_passivate, <<"k">>}, get, infinity),
    persistent_term:put(self_calling_passivate_result, R),
    {ok, S}.

seed() ->
    ok = dreamvm_grain:register_type(self_calling_passivate, #{durability => none}),
    0 = dreamvm_grain:call({self_calling_passivate, <<"k">>}, get),
    ok.

result() ->
    {error, calling_self} = persistent_term:get(self_calling_passivate_result),
    ok.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("self_calling_passivate", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    assert_eval_ok(&mut vm, "self_calling_passivate", "seed");
    host.passivate_grain_blocking(
        &GrainKey::from_static("self_calling_passivate", "k"),
        Duration::from_secs(2),
    )
    .expect("the passivation finishes");
    assert_eval_ok(&mut vm, "self_calling_passivate", "result");
}

/// A grain process whose activation was aborted while it booted is told to stop, not to
/// enter its message loop.
#[test]
fn beam_readiness_of_an_aborted_activation_says_stop() {
    let source = r#"
-module(ready_probe).
-export([activate/2, handle_call/3, run/0]).

activate(_Id, _Restored) -> {ok, 0}.
handle_call(get, _From, S) -> {reply, S}.

run() ->
    ok = dreamvm_grain:register_type(ready_probe, #{durability => none}),
    0 = dreamvm_grain:call({ready_probe, <<"k">>}, get),
    %% No activation holds this token, as after an abort unregistered it.
    stop = '__dreamvm_host':'__actor_mark_ready__'(987654321),
    ok.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("ready_probe", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    assert_eval_ok(&mut vm, "ready_probe", "run");
}

#[test]
fn beam_passivation_request_stands_when_its_turn_fails() {
    let source = r#"
-module(fail_after_passivate).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, passivate/1, run/0]).

activate(_Id, _Restored) -> {ok, 0}.

handle_call(request_and_fail, _From, _S) ->
    ok = dreamvm_grain:passivate(),
    {error, boom}.

passivate(S) ->
    persistent_term:put(fail_after_passivate_ran, true),
    {ok, S}.

run() ->
    ok = dreamvm_grain:register_type(fail_after_passivate, #{durability => none}),
    {error, boom} = dreamvm_grain:call({fail_after_passivate, <<"k">>}, request_and_fail),
    wait_passivated(100).

wait_passivated(0) -> not_passivated;
wait_passivated(N) ->
    case persistent_term:get(fail_after_passivate_ran, false) of
        true -> ok;
        false -> timer:sleep(10), wait_passivated(N - 1)
    end.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("fail_after_passivate", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    assert_eval_ok(&mut vm, "fail_after_passivate", "run");
}

const REPLAY_PROBE_ERL: &str = r#"
-module(replay_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_cast/2]).
-export([register/0, work/0, get/0, boom/0, guarded/0, carry_on/0, nested/0,
         nested_state/0, pings/0, runs/1]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(work, _From, S) ->
    A = dreamvm_grain:effect(first, fun() -> bump(first), 7 end),
    B = dreamvm_grain:effect(second, fun() -> bump(second), 8 end),
    {reply, {A, B}, {A, B}};
handle_call(notify, _From, _S) ->
    Sent = dreamvm_grain:cast({replay_probe, <<"pings">>}, ping),
    {reply, Sent, Sent};
handle_call(nested, _From, _S) ->
    R = dreamvm_grain:effect(outer, fun() ->
        _ = dreamvm_grain:cast({replay_probe, <<"pings">>}, ping),
        bump(outer),
        done
    end),
    {reply, R, R};
handle_call(boom, _From, _S) -> erlang:error(boom);
handle_call(guarded, _From, _S) ->
    R = try dreamvm_grain:effect(first, fun() -> bump(guarded), 7 end)
        catch _:_ -> caught
        end,
    {reply, R, R};
handle_call(carry_on, _From, _S) ->
    _ = dreamvm_grain:effect(first, fun() -> bump(carry_first), 7 end),
    B = dreamvm_grain:effect(second, fun() -> bump(carry_second), 8 end),
    {reply, B, B};
handle_call(get, _From, S) -> {reply, S}.

handle_cast(ping, N) -> {noreply, N + 1}.

bump(Name) ->
    Key = {?MODULE, Name},
    persistent_term:put(Key, persistent_term:get(Key, 0) + 1).

register() ->
    dreamvm_grain:register_type(replay_probe, #{durability => journal}).

work() -> dreamvm_grain:call({replay_probe, <<"w">>}, get).
get() -> dreamvm_grain:call({replay_probe, <<"n">>}, get).
boom() -> dreamvm_grain:call({replay_probe, <<"b">>}, get).
guarded() -> dreamvm_grain:call({replay_probe, <<"g">>}, get).
carry_on() -> dreamvm_grain:call({replay_probe, <<"c">>}, get).
nested() -> dreamvm_grain:call({replay_probe, <<"x">>}, nested).
nested_state() -> dreamvm_grain:call({replay_probe, <<"x">>}, get).
pings() -> dreamvm_grain:call({replay_probe, <<"pings">>}, get).
runs(Name) -> persistent_term:get({?MODULE, Name}, 0).
"#;

/// Seed one journaled `turn` for `id` straight into `store`, as a crash would leave it.
fn seed_replay_probe_turn(
    store: &InMemoryGrainStore,
    id: &str,
    request: &str,
    effects: &[Vec<u8>],
    committed: bool,
) {
    use dreamvm_core_actor::grain::{GrainStorageAdapter, JournalRecord, JournalTurnKind};

    let key = GrainKey::from_static("replay_probe", id);
    let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
    let mut records = vec![JournalRecord::TurnStart {
        turn_seq: 1,
        schema: 1,
        request_id: None,
        kind: JournalTurnKind::Call,
        payload: etf(&Atom::known(request)),
    }];
    for (idx, result_bytes) in effects.iter().enumerate() {
        records.push(JournalRecord::EffectCompletion {
            turn_seq: 1,
            effect_idx: idx as u32,
            result_bytes: result_bytes.clone(),
        });
    }
    if committed {
        records.push(JournalRecord::TurnCommit {
            turn_seq: 1,
            reply_bytes: Vec::new(),
        });
    }
    store
        .append_journal(&key, epoch, &records)
        .expect("seed journal");
}

fn etf(value: &impl dreamvm_nif::core_codec::BeamEncode) -> Vec<u8> {
    dreamvm_host_runtime::grain_host::encode_grain_bytes(value).unwrap()
}

fn assert_tuple(outcome: ExecOutcome, expected: &[Term]) {
    match outcome {
        ExecOutcome::Value(Term::Tuple(ref items)) if items.as_slice() == expected => {}
        other => panic!("expected {expected:?}, got {other:?}"),
    }
}

fn assert_error(outcome: ExecOutcome) {
    match outcome {
        ExecOutcome::Value(Term::Tuple(ref items)) if matches!(items.first(), Some(Term::Atom(a)) if a.as_str() == "error") =>
            {}
        other => panic!("expected an error, got {other:?}"),
    }
}

fn assert_seven_eight(outcome: ExecOutcome) {
    match outcome {
        ExecOutcome::Value(Term::Tuple(ref items)) => {
            assert_eq!(
                items.iter().map(term_int).collect::<Vec<_>>(),
                [Some(7), Some(8)]
            );
        }
        other => panic!("expected {{7, 8}}, got {other:?}"),
    }
}

fn replay_probe_runs(vm: &mut VmIsolate, effect: &str) -> i64 {
    match vm
        .run_scheduled_etf("replay_probe", "runs", &[Term::Atom(Atom::known(effect))])
        .expect("runs")
    {
        ExecOutcome::Value(ref term) if term_int(term).is_some() => term_int(term).unwrap(),
        other => panic!("expected a run count, got {other:?}"),
    }
}

fn replay_probe_vm(tmp: &Path) -> (VmIsolate, Arc<GrainHost>, Arc<InMemoryGrainStore>) {
    let ebin = compile_erl_batch(tmp, &[("replay_probe", REPLAY_PROBE_ERL)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    host.set_default_store(store.clone());
    assert_eval_ok(&mut vm, "replay_probe", "register");
    (vm, host, store)
}

/// Replaying a committed turn runs none of its effects: a cast is not sent again and returns
/// its recorded outcome, and an effect the turn never recorded fails the activation instead
/// of running.
#[test]
fn beam_committed_replay_runs_no_live_effects() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut vm, _host, store) = replay_probe_vm(tmp.path());
    let error = Term::Atom(Atom::known("error"));

    let not_found = (Atom::known("error"), Atom::known("grain_not_found"));
    seed_replay_probe_turn(&store, "n", "notify", &[etf(&not_found)], true);
    assert_tuple(
        vm.run_scheduled_etf("replay_probe", "get", &[])
            .expect("get"),
        &[error.clone(), Term::Atom(Atom::known("grain_not_found"))],
    );
    assert_eq!(
        eval_int(&mut vm, "replay_probe", "pings"),
        0,
        "cast sent again"
    );

    seed_replay_probe_turn(&store, "w", "work", &[etf(&7_i64)], true);
    let diverged = Term::Tuple(vec![
        Term::Atom(Atom::known("replay_diverged")),
        Term::SmallInteger(1),
    ]);
    assert_tuple(
        vm.run_scheduled_etf("replay_probe", "work", &[])
            .expect("work"),
        &[error, diverged],
    );
    assert_eq!(
        replay_probe_runs(&mut vm, "second"),
        0,
        "unrecorded effect ran"
    );

    // A replayed callback that raises fails the activation instead of leaving callers waiting.
    seed_replay_probe_turn(&store, "b", "boom", &[], true);
    let outcome = vm
        .run_scheduled_etf("replay_probe", "boom", &[])
        .expect("boom");
    assert!(
        !matches!(&outcome, ExecOutcome::Value(Term::Tuple(items))
            if items.get(1) == Some(&Term::Atom(Atom::known("timeout")))),
        "{outcome:?}"
    );
    assert_error(outcome);
}

/// A recorded effect result that no longer decodes fails the replay as diverged, even when
/// the callback catches what the effect returned, rather than replaying it on other results.
#[test]
fn beam_unreadable_recorded_effect_fails_the_replay() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut vm, _host, store) = replay_probe_vm(tmp.path());

    // A version byte with nothing after it is not a term.
    seed_replay_probe_turn(&store, "g", "guarded", &[vec![131]], true);
    let diverged = Term::Tuple(vec![
        Term::Atom(Atom::known("replay_diverged")),
        Term::SmallInteger(1),
    ]);
    assert_tuple(
        vm.run_scheduled_etf("replay_probe", "guarded", &[])
            .expect("guarded"),
        &[Term::Atom(Atom::known("error")), diverged],
    );
    assert_eq!(
        replay_probe_runs(&mut vm, "guarded"),
        0,
        "the effect ran live in place of its recorded result"
    );

    // An interrupted turn whose callback ignores the divergence result runs no later
    // effect live either.
    seed_replay_probe_turn(&store, "c", "carry_on", &[vec![131]], false);
    let outcome = vm
        .run_scheduled_etf("replay_probe", "carry_on", &[])
        .expect("carry_on");
    assert_eq!(
        replay_probe_runs(&mut vm, "carry_second"),
        0,
        "an effect after the divergence ran live"
    );
    assert_eq!(replay_probe_runs(&mut vm, "carry_first"), 0);
    assert_error(outcome);
}

/// An effect is one journal boundary: a cast inside its fun runs with the fun, and replay
/// returns the effect's recorded result without running the fun or the cast again.
#[test]
fn beam_nested_effect_replays_as_one_effect() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut vm, host, _store) = replay_probe_vm(tmp.path());
    let done = || ExecOutcome::Value(Term::Atom(Atom::known("done")));

    assert_eq!(
        vm.run_scheduled_etf("replay_probe", "nested", &[])
            .expect("nested"),
        done()
    );
    assert_eq!(eval_int(&mut vm, "replay_probe", "pings"), 1);
    assert_eq!(replay_probe_runs(&mut vm, "outer"), 1);

    host.evict_without_passivate_blocking(
        &GrainKey::from_static("replay_probe", "x"),
        Duration::from_secs(2),
    )
    .expect("evict");
    assert_eq!(
        vm.run_scheduled_etf("replay_probe", "nested_state", &[])
            .expect("replay"),
        done()
    );
    assert_eq!(replay_probe_runs(&mut vm, "outer"), 1, "the fun ran again");
    assert_eq!(
        eval_int(&mut vm, "replay_probe", "pings"),
        1,
        "the cast ran again"
    );
}

/// The interrupted last turn resumes once: recorded effects replay, later effects run
/// live and are journaled with the turn's commit, so the next activation runs none. A live
/// effect that cannot be journaled stops the turn before it commits.
#[test]
fn beam_interrupted_turn_commits_when_it_resumes() {
    use dreamvm_core_actor::grain::{FaultAction, FaultOp, GrainStorageAdapter, JournalRecord};

    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut vm, host, store) = replay_probe_vm(tmp.path());
    let key = GrainKey::from_static("replay_probe", "w");
    seed_replay_probe_turn(&store, "w", "work", &[etf(&7_i64)], false);

    store.faults().inject(
        Some(FaultOp::AppendJournal),
        Some(key.clone()),
        1,
        FaultAction::FailIo("effect write failed".into()),
    );
    assert_error(
        vm.run_scheduled_etf("replay_probe", "work", &[])
            .expect("work"),
    );
    let journal = store.fence_bump_and_load(&key, 1).expect("load").journal;
    assert!(
        !journal
            .iter()
            .any(|rec| matches!(rec, JournalRecord::TurnCommit { .. })),
        "committed without its effect: {journal:?}"
    );
    assert_eq!(replay_probe_runs(&mut vm, "second"), 1);

    assert_seven_eight(
        vm.run_scheduled_etf("replay_probe", "work", &[])
            .expect("work"),
    );
    assert_eq!(
        replay_probe_runs(&mut vm, "first"),
        0,
        "recorded effect ran"
    );
    assert_eq!(replay_probe_runs(&mut vm, "second"), 2);

    host.evict_without_passivate_blocking(&key, Duration::from_secs(2))
        .expect("evict");
    assert_seven_eight(
        vm.run_scheduled_etf("replay_probe", "work", &[])
            .expect("work"),
    );
    assert_eq!(
        replay_probe_runs(&mut vm, "second"),
        2,
        "ran again on reactivation"
    );
}

const OUTCOMES_PROBE_ERL: &str = r#"
-module(outcomes_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).
-export([register/0, run/0, get/0]).

activate(_Id, fresh) -> {ok, #{}};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(remind, _From, S) ->
    R = dreamvm_grain:schedule_reminder(r, {after_ms, 600000}, x),
    {reply, R, S#{remind => R}};
handle_call(cancel, _From, S) ->
    {ok, Id} = dreamvm_grain:schedule_reminder(c, {after_ms, 600000}, x),
    R = dreamvm_grain:cancel_reminder(Id),
    {reply, R, S#{cancel => R}};
handle_call(ask, _From, S) ->
    R = dreamvm_grain:call({outcomes_sleepy, <<"z">>}, nap, 20),
    {reply, R, S#{ask => R}};
handle_call(nap, _From, S) ->
    timer:sleep(300),
    {reply, ok, S};
handle_call(get, _From, S) -> {reply, S}.

register() ->
    ok = dreamvm_grain:register_type(outcomes_probe, #{durability => journal}),
    dreamvm_grain:register_type(outcomes_sleepy, #{module => ?MODULE}).

run() ->
    {error, _} = dreamvm_grain:call({outcomes_probe, <<"o">>}, remind),
    {error, _} = dreamvm_grain:call({outcomes_probe, <<"o">>}, cancel),
    {error, timeout} = dreamvm_grain:call({outcomes_probe, <<"o">>}, ask),
    ok.

get() -> dreamvm_grain:call({outcomes_probe, <<"o">>}, get).
"#;

/// A handled error from scheduling or cancelling a reminder, or from an outbound call that
/// timed out, is journaled with the turn, so replay returns the same error.
#[test]
fn beam_replay_returns_recorded_error_outcomes() {
    use dreamvm_core_actor::grain::{FaultAction, FaultOp};

    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("outcomes_probe", OUTCOMES_PROBE_ERL)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    host.set_default_store(store.clone());
    let key = GrainKey::from_static("outcomes_probe", "o");

    assert_eval_ok(&mut vm, "outcomes_probe", "register");
    store.faults().inject(
        Some(FaultOp::PutReminder),
        Some(key.clone()),
        1,
        FaultAction::FailIo("reminder write failed".into()),
    );
    store.faults().inject(
        Some(FaultOp::AckReminder),
        Some(key.clone()),
        1,
        FaultAction::FailIo("reminder delete failed".into()),
    );
    assert_eval_ok(&mut vm, "outcomes_probe", "run");
    let live = vm
        .run_scheduled_etf("outcomes_probe", "get", &[])
        .expect("get");

    host.evict_without_passivate_blocking(&key, Duration::from_secs(2))
        .expect("evict");
    let replayed = vm
        .run_scheduled_etf("outcomes_probe", "get", &[])
        .expect("get");
    assert_eq!(replayed, live, "replay rebuilt a different state");
}

const ABORT_PROBE_ERL: &str = r#"
-module(abort_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).
-export([register/1, live/0, after_recovery/0, value/0, add/1, runs/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call({add, N}, _From, S) -> {reply, S + N, S + N};
handle_call(refuse, _From, S) ->
    persistent_term:put({?MODULE, runs}, runs() + 1),
    ok = dreamvm_grain:put_state(S + 100),
    {error, refused};
handle_call(crash, _From, S) ->
    ok = dreamvm_grain:put_state(S + 1000),
    erlang:error(boom);
handle_call(get, _From, S) -> {reply, S}.

register(Reentrancy) ->
    dreamvm_grain:register_type(abort_probe, #{durability => journal, reentrancy => Reentrancy}).

call(Req) -> dreamvm_grain:call({abort_probe, <<"a">>}, Req, #{request_id => 4242}).
call_once(Req) -> dreamvm_grain:call({abort_probe, <<"a">>}, Req).

live() ->
    5 = call_once({add, 5}),
    {error, refused} = call(refuse),
    5 = call_once(get),
    {error, {callback_exception, error, boom}} = call_once(crash),
    6 = call_once({add, 1}),
    ok.

after_recovery() ->
    6 = call_once(get),
    {error, refused} = call(refuse),
    7 = call_once({add, 1}),
    ok.

value() -> call_once(get).

add(N) -> call_once({add, N}).

runs() -> persistent_term:get({?MODULE, runs}, 0).
"#;

/// Starts a VM with the abort probe registered under `reentrancy`.
fn abort_probe_vm(
    tmp: &Path,
    reentrancy: &'static str,
) -> (VmIsolate, Arc<GrainHost>, Arc<InMemoryGrainStore>) {
    let ebin = compile_erl_batch(tmp, &[("abort_probe", ABORT_PROBE_ERL)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    host.set_default_store(store.clone());
    let registered = vm
        .run_scheduled_etf(
            "abort_probe",
            "register",
            &[Term::Atom(Atom::known(reentrancy))],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );
    (vm, host, store)
}

/// A journaled turn that fails is closed with an abort record, whether turns run one at a
/// time or reentrantly: the grain still activates after the failure, replay skips the
/// failed turn, a retried request gets the failed turn's error reply without running
/// again, and the failed turn's state changes never survive.
fn failed_journal_turn_aborts(reentrancy: &'static str) {
    use dreamvm_core_actor::grain::{GrainStorageAdapter, JournalRecord};

    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut vm, host, store) = abort_probe_vm(tmp.path(), reentrancy);
    let key = GrainKey::from_static("abort_probe", "a");

    assert_eval_ok(&mut vm, "abort_probe", "live");
    assert_eq!(eval_int(&mut vm, "abort_probe", "runs"), 1);

    host.evict_without_passivate_blocking(&key, Duration::from_secs(2))
        .expect("evict");
    let aborts = store
        .fence_bump_and_load(&key, 1)
        .expect("load")
        .journal
        .iter()
        .filter(|rec| matches!(rec, JournalRecord::TurnAbort { .. }))
        .count();
    assert_eq!(aborts, 2, "each failed turn is closed");
    assert_eval_ok(&mut vm, "abort_probe", "after_recovery");
    assert_eq!(
        eval_int(&mut vm, "abort_probe", "runs"),
        1,
        "the retried request ran again"
    );

    host.evict_without_passivate_blocking(&key, Duration::from_secs(2))
        .expect("evict");
    assert_eq!(eval_int(&mut vm, "abort_probe", "value"), 7);
}

#[test]
fn beam_failed_journal_turn_aborts_and_the_grain_reactivates() {
    failed_journal_turn_aborts("none");
}

#[test]
fn beam_failed_reentrant_journal_turn_aborts_and_the_grain_reactivates() {
    failed_journal_turn_aborts("call_chain");
}

/// A reentrant turn whose grouped journal write fails stops the activation before its
/// state can be served or saved: the next activation recovers the last committed state.
#[test]
fn beam_rejected_reentrant_commit_never_serves_its_state() {
    use dreamvm_core_actor::grain::{FaultAction, FaultOp};

    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut vm, host, store) = abort_probe_vm(tmp.path(), "call_chain");
    let key = GrainKey::from_static("abort_probe", "a");
    let add = |vm: &mut VmIsolate, n: i32| {
        vm.run_scheduled_etf("abort_probe", "add", &[Term::Integer(n)])
            .expect("add")
    };

    assert_eq!(add(&mut vm, 5), ExecOutcome::Value(Term::SmallInteger(5)));
    store.faults().inject(
        Some(FaultOp::AppendJournal),
        Some(key.clone()),
        1,
        FaultAction::FailIo("commit write failed".into()),
    );
    assert_error(add(&mut vm, 10));
    assert_eq!(
        eval_int(&mut vm, "abort_probe", "value"),
        5,
        "rejected state served"
    );
    host.passivate_grain_blocking(&key, Duration::from_secs(2))
        .expect("passivate");
    assert_eq!(
        eval_int(&mut vm, "abort_probe", "value"),
        5,
        "rejected state saved"
    );
}

// ============================================================================
// `Availability` branch activation on a node that is back in the majority
// ============================================================================

/// A hit counter whose `merge/3` adds the branch's count to the main copy.
fn heal_counter_erl(module: &str) -> String {
    format!(
        r#"
-module({module}).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, merge/3]).

activate(_Id, fresh) -> {{ok, 0}};
activate(_Id, {{snapshot, S}}) -> {{ok, S}}.

handle_call({{add, N}}, _From, S) ->
    {{reply, S + N, S + N}};
handle_call({{add_then_passivate, N}}, _From, S) ->
    ok = dreamvm_grain:passivate(),
    {{reply, S + N, S + N}}.

merge(Main, Branch, _Meta) -> {{ok, Main + Branch}}.
"#
    )
}

const HEAL_DRIVER_ERL: &str = r#"
-module(heal_driver).
-export([register/2, call/2]).

register(Type, Durability) ->
    dreamvm_grain:register_type(Type, #{durability => Durability, partition => availability}).

call(Type, Req) ->
    try dreamvm_grain:call({Type, <<"api">>}, Req) of
        Reply -> Reply
    catch
        Class:Reason -> {Class, Reason}
    end.
"#;

/// Calls `grain_type`'s `<<"api">>` grain with `{Op, N}` and returns the integer
/// reply, or the reply term if it is not an integer.
fn heal_call(
    vm: &mut VmIsolate,
    grain_type: &'static str,
    op: &'static str,
    n: i32,
) -> Result<i64, String> {
    let req = Term::Tuple(vec![Term::Atom(Atom::known(op)), Term::Integer(n)]);
    match vm
        .run_scheduled_etf(
            "heal_driver",
            "call",
            &[Term::Atom(Atom::known(grain_type)), req],
        )
        .expect("heal_driver:call/2")
    {
        ExecOutcome::Value(Term::SmallInteger(v)) => Ok(i64::from(v)),
        ExecOutcome::Value(Term::Integer(v)) => Ok(i64::from(v)),
        other => Err(format!("{other:?}")),
    }
}

/// After its node regains the majority, a BEAM branch activation hands its next
/// call to the main copy, which merges the branch when it activates.
#[test]
fn beam_branch_activation_retires_once_its_node_is_back_in_the_majority() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let snapshot_erl = heal_counter_erl("heal_snapshot_counter");
    let journal_erl = heal_counter_erl("heal_journal_counter");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("heal_snapshot_counter", &snapshot_erl),
            ("heal_journal_counter", &journal_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = vm.grain_host();

    for (grain_type, durability) in [
        ("heal_snapshot_counter", "snapshot"),
        ("heal_journal_counter", "journal"),
    ] {
        let registered = vm
            .run_scheduled_etf(
                "heal_driver",
                "register",
                &[
                    Term::Atom(Atom::known(grain_type)),
                    Term::Atom(Atom::known(durability)),
                ],
            )
            .expect("register");
        assert!(
            matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
            "{registered:?}"
        );

        host.quorum().set_voters(3, 2);
        let idle = host.info().active_grains;
        assert_eq!(
            heal_call(&mut vm, grain_type, "add_then_passivate", 100),
            Ok(100)
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while host.info().active_grains > idle {
            assert!(
                std::time::Instant::now() < deadline,
                "main copy never passivated"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        host.quorum().set_voters(3, 1);
        assert_eq!(
            heal_call(&mut vm, grain_type, "add", 40),
            Ok(40),
            "{durability}: branch turn"
        );

        host.quorum().set_voters(3, 2);
        assert_eq!(
            heal_call(&mut vm, grain_type, "add", 1),
            Ok(141),
            "{durability}: 100 saved + 40 merged + 1"
        );
    }
}

/// Reconciling an Erlang grain activates a main copy that is not running and returns once
/// it has started, which merges the stored branch, and merges into a running one between
/// its turns, keeping its unsaved updates and saving the merged state, without activating it
/// again.
#[cfg(feature = "tokio")]
#[test]
fn beam_reconcile_activates_a_stopped_main_copy_and_merges_into_a_running_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let counter_erl = heal_counter_erl("reconciled_counter");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("reconciled_counter", &counter_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = vm.grain_host();
    let grain_type = "reconciled_counter";
    let key = GrainKey::from_static(grain_type, "api");
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let registered = vm
        .run_scheduled_etf(
            "heal_driver",
            "register",
            &[
                Term::Atom(Atom::known(grain_type)),
                Term::Atom(Atom::known("snapshot")),
            ],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );

    // The main copy saves 100 and stops; a branch then records 40.
    host.quorum().set_voters(3, 2);
    let idle = host.info().active_grains;
    assert_eq!(
        heal_call(&mut vm, grain_type, "add_then_passivate", 100),
        Ok(100)
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while host.info().active_grains > idle {
        assert!(
            std::time::Instant::now() < deadline,
            "main copy never passivated"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    host.quorum().set_voters(3, 1);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 40), Ok(40), "branch");

    host.quorum().set_voters(3, 2);
    assert_eq!(
        rt.block_on(host.reconcile_branches(&key)),
        Ok(0),
        "the activation merges the branch"
    );
    let store = host.default_store();
    assert!(
        store.list_branches(&key).expect("branches").is_empty(),
        "merged before the reconciliation returned"
    );
    assert_eq!(heal_call(&mut vm, grain_type, "add", 1), Ok(141));
    assert_eq!(rt.block_on(host.reconcile_branches(&key)), Ok(0));

    // The running main copy counts 10 it has not saved. Its node then falls into the
    // minority, where a call records 7 on a new branch while the main copy keeps its state
    // aside.
    assert_eq!(heal_call(&mut vm, grain_type, "add", 10), Ok(151));
    host.quorum().set_voters(3, 1);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 7), Ok(7), "branch");
    host.quorum().set_voters(3, 2);
    assert_eq!(store.list_branches(&key).expect("branches").len(), 1);

    let activations = host.info().total_activations;
    assert_eq!(rt.block_on(host.reconcile_branches(&key)), Ok(1));
    assert!(store.list_branches(&key).expect("branches").is_empty());
    assert_eq!(
        heal_call(&mut vm, grain_type, "add", 0),
        Ok(158),
        "the merge keeps the unsaved 10 and adds the branch's 7"
    );
    assert_eq!(
        host.info().total_activations,
        activations,
        "the running main copy merged without activating again"
    );
    assert_eq!(rt.block_on(host.reconcile_branches(&key)), Ok(0));

    // The merge saved the merged state: a crash loses nothing it merged.
    host.evict_without_passivate_blocking(&key, Duration::from_secs(5))
        .expect("evict");
    assert_eq!(heal_call(&mut vm, grain_type, "add", 0), Ok(158));
}

/// A journaled main copy that merges while running saves a snapshot covering the journal
/// turns it prunes, so recovery right after the merge, and after later turns, finds every
/// update.
#[cfg(feature = "tokio")]
#[test]
fn beam_journal_live_merge_survives_recovery() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let counter_erl = heal_counter_erl("live_journal_counter");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("live_journal_counter", &counter_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = vm.grain_host();
    let grain_type = "live_journal_counter";
    let key = GrainKey::from_static(grain_type, "api");
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let registered = vm
        .run_scheduled_etf(
            "heal_driver",
            "register",
            &[
                Term::Atom(Atom::known(grain_type)),
                Term::Atom(Atom::known("journal")),
            ],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );

    host.quorum().set_voters(3, 2);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 100), Ok(100));
    assert_eq!(heal_call(&mut vm, grain_type, "add", 10), Ok(110));
    host.quorum().set_voters(3, 1);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 7), Ok(7), "branch");
    host.quorum().set_voters(3, 2);
    assert_eq!(rt.block_on(host.reconcile_branches(&key)), Ok(1));

    host.evict_without_passivate_blocking(&key, Duration::from_secs(5))
        .expect("evict");
    assert_eq!(heal_call(&mut vm, grain_type, "add", 0), Ok(117));
    assert_eq!(heal_call(&mut vm, grain_type, "add", 5), Ok(122));
    host.evict_without_passivate_blocking(&key, Duration::from_secs(5))
        .expect("evict");
    assert_eq!(heal_call(&mut vm, grain_type, "add", 0), Ok(122));
}

/// An interleaving Erlang grain whose turn waits on an outbound call runs other calls
/// meanwhile, but a merge requested then waits for that turn to finish: the turn's
/// continuation sees the main copy's state without the branch, and the next call sees it
/// merged.
#[cfg(feature = "tokio")]
#[test]
fn beam_live_merge_waits_for_a_reentrant_turn_to_finish() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let relay_erl = r#"
-module(relay_counter).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_continue/2, merge/3]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call({add, N}, _From, S) ->
    {reply, S + N, S + N};
handle_call({relay, Ms}, _From, _S) ->
    {call_and_continue, {slow_peer, <<"p">>}, {sleep, Ms}, 5000, relayed}.

handle_continue({relayed, _Peer}, Latest) ->
    {reply, Latest, Latest}.

merge(Main, Branch, _Meta) -> {ok, Main + Branch}.
"#;
    let peer_erl = r#"
-module(slow_peer).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, _Restored) -> {ok, none}.

handle_call({sleep, Ms}, _From, S) ->
    receive after Ms -> ok end,
    {reply, ok, S}.
"#;
    let driver_erl = r#"
-module(relay_driver).
-export([register/0]).

register() ->
    ok = dreamvm_grain:register_type(slow_peer, #{durability => none}),
    dreamvm_grain:register_type(relay_counter, #{
        durability => snapshot,
        partition => availability,
        reentrancy => interleave
    }).
"#;
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("relay_counter", relay_erl),
            ("slow_peer", peer_erl),
            ("relay_driver", driver_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = vm.grain_host();
    let grain_type = "relay_counter";
    let key = GrainKey::from_static(grain_type, "api");
    let registered = vm
        .run_scheduled_etf("relay_driver", "register", &[])
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );

    host.quorum().set_voters(3, 2);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 100), Ok(100));
    host.quorum().set_voters(3, 1);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 7), Ok(7), "branch");
    host.quorum().set_voters(3, 2);

    // The merge is requested while the relay turn waits on the slow peer.
    let merger = {
        let host = Arc::clone(&host);
        let key = key.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            tokio::runtime::Runtime::new()
                .expect("tokio runtime")
                .block_on(host.reconcile_branches(&key))
        })
    };
    assert_eq!(
        heal_call(&mut vm, grain_type, "relay", 400),
        Ok(100),
        "the waiting turn's continuation does not see the branch"
    );
    assert_eq!(merger.join().expect("merger"), Ok(1));
    assert_eq!(heal_call(&mut vm, grain_type, "add", 0), Ok(107));
}

/// Reconciling an Erlang grain whose process has died, whether before the merge arrives or
/// while `merge/3` runs, merges into a new activation instead of waiting on the dead one.
#[cfg(feature = "tokio")]
#[test]
fn beam_reconcile_survives_a_killed_main_copy() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let counter_erl = heal_counter_erl("killed_merge_counter").replace(
        "merge(Main, Branch, _Meta) -> {ok, Main + Branch}.",
        r"merge(Main, Branch, _Meta) ->
    case persistent_term:get(block_merge, false) of
        true ->
            persistent_term:put(block_merge, false),
            register(merging_grain, self()),
            receive go -> ok after 5000 -> ok end;
        false ->
            ok
    end,
    {ok, Main + Branch}.",
    );
    assert!(counter_erl.contains("merging_grain"));
    let control_erl = r#"
-module(merge_control).
-export([block_next/0, merging/0, kill_grain/0, kill_merging/0]).

block_next() -> persistent_term:put(block_merge, true), ok.
merging() -> whereis(merging_grain) =/= undefined.
kill_grain() ->
    kill(maps:get(pid, dreamvm_grain:info({killed_merge_counter, <<"api">>}))).
kill_merging() -> kill(whereis(merging_grain)).

kill(Pid) ->
    Ref = erlang:monitor(process, Pid),
    exit(Pid, kill),
    receive {'DOWN', Ref, process, Pid, _} -> ok after 2000 -> still_running end.
"#;
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("killed_merge_counter", &counter_erl),
            ("merge_control", control_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = vm.grain_host();
    let grain_type = "killed_merge_counter";
    let key = GrainKey::from_static(grain_type, "api");
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let registered = vm
        .run_scheduled_etf(
            "heal_driver",
            "register",
            &[
                Term::Atom(Atom::known(grain_type)),
                Term::Atom(Atom::known("snapshot")),
            ],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );
    let control = |vm: &mut VmIsolate, fun: &str| match vm
        .run_scheduled_etf("merge_control", fun, &[])
        .expect("merge_control")
    {
        ExecOutcome::Value(Term::Atom(ref a)) => a.as_str().to_owned(),
        other => panic!("merge_control:{fun}/0 returned {other:?}"),
    };
    let reconcile = |host: &Arc<dreamvm_host_runtime::grain_host::GrainHost>| {
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), host.reconcile_branches(&key)).await
        })
        .expect("the reconciliation returned")
    };
    let store = host.default_store();

    // The main copy's process is killed before the merge arrives.
    host.quorum().set_voters(3, 2);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 100), Ok(100));
    host.quorum().set_voters(3, 1);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 7), Ok(7), "branch");
    host.quorum().set_voters(3, 2);
    assert_eq!(control(&mut vm, "kill_grain"), "ok");
    assert_eq!(reconcile(&host), Ok(0), "the new activation merges it");
    assert!(store.list_branches(&key).expect("branches").is_empty());
    assert_eq!(heal_call(&mut vm, grain_type, "add", 0), Ok(7));

    // The process is killed while `merge/3` runs.
    host.quorum().set_voters(3, 1);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 5), Ok(5), "branch");
    host.quorum().set_voters(3, 2);
    assert_eq!(control(&mut vm, "block_next"), "ok");
    let merging = {
        let host = Arc::clone(&host);
        let key = key.clone();
        std::thread::spawn(move || {
            tokio::runtime::Runtime::new()
                .expect("tokio runtime")
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(10), host.reconcile_branches(&key))
                        .await
                })
        })
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while control(&mut vm, "merging") != "true" {
        assert!(std::time::Instant::now() < deadline, "merge/3 never ran");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(control(&mut vm, "kill_merging"), "ok");
    assert_eq!(
        merging
            .join()
            .expect("reconciling thread")
            .expect("the reconciliation returned"),
        Ok(0),
        "the new activation merges it"
    );
    assert!(store.list_branches(&key).expect("branches").is_empty());
    assert_eq!(heal_call(&mut vm, grain_type, "add", 0), Ok(12));
}

/// A running Erlang grain's `merge/3` that fails answers the reconciliation with the error,
/// keeps the branch stored and the main copy's state as it was, and the main copy keeps
/// serving.
#[cfg(feature = "tokio")]
#[test]
fn beam_failed_live_merge_keeps_the_branch_and_the_main_state() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let counter_erl = heal_counter_erl("picky_merge_counter").replace(
        "merge(Main, Branch, _Meta) -> {ok, Main + Branch}.",
        "merge(_Main, 13, _Meta) -> {error, unlucky};\nmerge(Main, Branch, _Meta) -> {ok, Main + Branch}.",
    );
    assert!(counter_erl.contains("{error, unlucky}"));
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("picky_merge_counter", &counter_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = vm.grain_host();
    let grain_type = "picky_merge_counter";
    let key = GrainKey::from_static(grain_type, "api");
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let registered = vm
        .run_scheduled_etf(
            "heal_driver",
            "register",
            &[
                Term::Atom(Atom::known(grain_type)),
                Term::Atom(Atom::known("snapshot")),
            ],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );

    host.quorum().set_voters(3, 2);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 100), Ok(100));
    host.quorum().set_voters(3, 1);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 13), Ok(13), "branch");
    host.quorum().set_voters(3, 2);

    let activations = host.info().total_activations;
    let refused = rt.block_on(host.reconcile_branches(&key));
    assert!(
        matches!(&refused, Err(GrainError::HandoffFailed(msg)) if msg.contains("unlucky")),
        "{refused:?}"
    );
    let store = host.default_store();
    assert_eq!(store.list_branches(&key).expect("branches").len(), 1);
    assert_eq!(
        heal_call(&mut vm, grain_type, "add", 1),
        Ok(101),
        "the main copy keeps its own state and serves"
    );
    assert_eq!(host.info().total_activations, activations);
}

/// Reconciling an Erlang grain whose `merge/3` fails reports the failed activation instead
/// of success, and the branch stays stored.
#[cfg(feature = "tokio")]
#[test]
fn beam_reconcile_reports_a_failed_merge() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let counter_erl = heal_counter_erl("refused_merge_counter").replace(
        "merge(Main, Branch, _Meta) -> {ok, Main + Branch}.",
        "merge(_Main, _Branch, _Meta) -> {error, refused}.",
    );
    assert!(counter_erl.contains("{error, refused}"));
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("refused_merge_counter", &counter_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = vm.grain_host();
    let grain_type = "refused_merge_counter";
    let key = GrainKey::from_static(grain_type, "api");
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let registered = vm
        .run_scheduled_etf(
            "heal_driver",
            "register",
            &[
                Term::Atom(Atom::known(grain_type)),
                Term::Atom(Atom::known("snapshot")),
            ],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );

    host.quorum().set_voters(3, 1);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 40), Ok(40), "branch");
    host.quorum().set_voters(3, 2);
    let reconciled = rt.block_on(host.reconcile_branches(&key));
    assert!(reconciled.is_err(), "{reconciled:?}");
    let store = host.default_store();
    assert_eq!(store.list_branches(&key).expect("branches").len(), 1);
}

/// A journaled main copy replays its own journal before it merges a stored branch, so the
/// merged snapshot covers the turns it prunes and an immediate second recovery, with no
/// passivation in between, still finds both copies' updates.
#[test]
fn beam_journal_main_replays_before_it_merges_a_branch() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let counter_erl = heal_counter_erl("boot_journal_counter");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("boot_journal_counter", &counter_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = vm.grain_host();
    let grain_type = "boot_journal_counter";
    let key = GrainKey::from_static(grain_type, "api");
    let timeout = Duration::from_secs(2);
    let registered = vm
        .run_scheduled_etf(
            "heal_driver",
            "register",
            &[
                Term::Atom(Atom::known(grain_type)),
                Term::Atom(Atom::known("journal")),
            ],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );

    // The main copy's update lives only in its journal.
    host.quorum().set_voters(3, 2);
    assert_eq!(heal_call(&mut vm, grain_type, "add", 100), Ok(100));
    host.evict_without_passivate_blocking(&key, timeout)
        .expect("evict");

    host.quorum().set_voters(3, 1);
    assert_eq!(
        heal_call(&mut vm, grain_type, "add", 40),
        Ok(40),
        "branch turn"
    );
    host.evict_without_passivate_blocking(&key, timeout)
        .expect("evict");

    host.quorum().set_voters(3, 2);
    for recovery in ["merge", "first recovery", "second recovery"] {
        assert_eq!(
            heal_call(&mut vm, grain_type, "add", 0),
            Ok(140),
            "{recovery}"
        );
        host.evict_without_passivate_blocking(&key, timeout)
            .expect("evict");
    }
}

const REM_UP_V1_ERL: &str = r#"
-module(rem_up_v1).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_reminder/2]).

activate(_Id, fresh) -> {ok, []};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(arm, _From, S) ->
    Now = erlang:system_time(millisecond),
    {ok, _} = dreamvm_grain:schedule_reminder(t, {one_shot, Now}, tick),
    {reply, ok, S};
handle_call(hits, _From, S) -> {reply, S}.

handle_reminder(#{payload := Payload}, S) -> {ok, [Payload | S]}.
"#;

const REM_UP_V2_ERL: &str = r#"
-module(rem_up_v2).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_reminder/2, upcast_entry/2]).
-export([seed/0, ticked/0, upgrade/0]).

activate(_Id, fresh) -> {ok, []};
activate(_Id, {snapshot, S}) -> {ok, S}.

upcast_entry(1, tick) -> {ok, tock};
upcast_entry(1, Req) -> {ok, Req}.

handle_call(arm, _From, S) ->
    Now = erlang:system_time(millisecond),
    {ok, _} = dreamvm_grain:schedule_reminder(t, {one_shot, Now}, tick),
    {reply, ok, S};
handle_call(hits, _From, S) -> {reply, S}.

handle_reminder(#{payload := Payload}, S) -> {ok, [Payload | S]}.

seed() ->
    ok = dreamvm_grain:register_type(rem_up, #{
        module => rem_up_v1, durability => journal, schema => 1
    }),
    ok = dreamvm_grain:call({rem_up, <<"replayed">>}, arm),
    dreamvm_grain:call({rem_up, <<"rewritten">>}, arm).

ticked() ->
    [tick] = dreamvm_grain:call({rem_up, <<"replayed">>}, hits),
    [tick] = dreamvm_grain:call({rem_up, <<"rewritten">>}, hits),
    ok.

%% One grain upcasts its reminder turn while it replays; `rewrite/1` upcasts the other's.
upgrade() ->
    ok = dreamvm_grain:register_type(rem_up, #{
        module => rem_up_v2, durability => journal, schema => 2
    }),
    [tock] = dreamvm_grain:call({rem_up, <<"replayed">>}, hits),
    {ok, 1} = dreamvm_grain:rewrite(rem_up),
    [tock] = dreamvm_grain:call({rem_up, <<"rewritten">>}, hits),
    ok.
"#;

/// A journaled reminder turn's schema covers its payload: replay and `rewrite/1` both hand
/// `upcast_entry/2` the reminder payload, not the reminder map around it.
#[test]
fn beam_replay_and_rewrite_upcast_the_same_reminder_payload() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[("rem_up_v1", REM_UP_V1_ERL), ("rem_up_v2", REM_UP_V2_ERL)],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    host.set_default_store(Arc::new(InMemoryGrainStore::new()));

    assert_eval_ok(&mut vm, "rem_up_v2", "seed");
    assert_eq!(host.tick_due_reminders(now_epoch_ms() + 100), 2);
    assert_eval_ok(&mut vm, "rem_up_v2", "ticked");
    for id in ["replayed", "rewritten"] {
        let key = GrainKey::from_static("rem_up", id);
        host.evict_without_passivate_blocking(&key, Duration::from_secs(2))
            .expect("evict");
    }
    assert_eval_ok(&mut vm, "rem_up_v2", "upgrade");
}

/// A main copy whose node falls into the minority keeps its own state aside and runs its
/// branch turns on the stored branch, or on `activate(Id, fresh)`, so `merge/3` counts each
/// update once. Back in the majority it serves its own state again, and passivating while
/// cut off saves the main copy, not the branch.
#[test]
fn beam_main_copy_cut_off_runs_its_branch_from_the_stored_branch() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let snapshot_erl = heal_counter_erl("aside_snapshot_counter");
    let journal_erl = heal_counter_erl("aside_journal_counter");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("aside_snapshot_counter", &snapshot_erl),
            ("aside_journal_counter", &journal_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = vm.grain_host();
    let timeout = Duration::from_secs(2);

    for (grain_type, durability) in [
        ("aside_snapshot_counter", "snapshot"),
        ("aside_journal_counter", "journal"),
    ] {
        let registered = vm
            .run_scheduled_etf(
                "heal_driver",
                "register",
                &[
                    Term::Atom(Atom::known(grain_type)),
                    Term::Atom(Atom::known(durability)),
                ],
            )
            .expect("register");
        assert!(
            matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
            "{registered:?}"
        );
        let key = GrainKey::from_static(grain_type, "api");
        let add = |vm: &mut VmIsolate, n| heal_call(vm, grain_type, "add", n);

        host.quorum().set_voters(3, 2);
        assert_eq!(add(&mut vm, 100), Ok(100));
        host.quorum().set_voters(3, 1);
        assert_eq!(add(&mut vm, 40), Ok(40), "{durability}: fresh branch");
        assert_eq!(add(&mut vm, 5), Ok(45), "{durability}: same branch");
        host.quorum().set_voters(3, 2);
        assert_eq!(add(&mut vm, 0), Ok(100), "{durability}: main state back");

        // Passivating while cut off saves the main copy; the next activation merges once.
        host.quorum().set_voters(3, 1);
        assert_eq!(add(&mut vm, 0), Ok(45), "{durability}: stored branch");
        host.passivate_grain_blocking(&key, timeout)
            .expect("passivate");
        host.quorum().set_voters(3, 2);
        assert_eq!(add(&mut vm, 0), Ok(145), "{durability}: merged once");
    }
}

const SIDE_PROBE_ERL: &str = r#"
-module(side_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, merge/3]).
-export([register/0, ping/0, remind/0, nested_after_split/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(wait, _From, S) ->
    R = dreamvm_grain:call({side_sleeper, <<"z">>}, nap, 5000),
    {reply, R, S};
handle_call(nap, _From, S) ->
    timer:sleep(600),
    {reply, napped, S};
handle_call(remind, _From, S) ->
    R = dreamvm_grain:schedule_reminder(r, {after_ms, 600000}, x),
    {reply, R, S};
handle_call(ping, _From, S) -> {reply, S + 1, S + 1}.

merge(Main, Branch, _Meta) -> {ok, Main + Branch}.

register() ->
    ok = dreamvm_grain:register_type(side_probe, #{
        durability => journal, partition => availability, reentrancy => interleave
    }),
    dreamvm_grain:register_type(side_sleeper, #{module => ?MODULE}).

ping() -> dreamvm_grain:call({side_probe, <<"s">>}, ping).

remind() -> dreamvm_grain:call({side_probe, <<"s">>}, remind).

%% The node falls into the minority while the first turn waits on an outbound call.
nested_after_split() ->
    Self = self(),
    spawn(fun() -> Self ! {waited, dreamvm_grain:call({side_probe, <<"s">>}, wait, 5000)} end),
    timer:sleep(400),
    Nested = dreamvm_grain:call({side_probe, <<"s">>}, ping, 5000),
    receive
        {waited, Waited} -> {Nested, Waited}
    after 5000 -> timeout
    end.
"#;

/// A main copy keeps each turn on one side of a network split: a branch turn cannot
/// change the main copy's reminders, and a turn admitted in the minority while a majority
/// turn is still waiting fails instead of writing the main journal.
#[test]
fn beam_turns_stay_on_their_side_of_a_split() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("side_probe", SIDE_PROBE_ERL)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    host.set_default_store(Arc::new(InMemoryGrainStore::new()));
    let minority_partition = || {
        ExecOutcome::Value(Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("minority_partition")),
        ]))
    };

    host.quorum().set_voters(3, 2);
    assert_eval_ok(&mut vm, "side_probe", "register");
    assert_eq!(eval_int(&mut vm, "side_probe", "ping"), 1);
    host.quorum().set_voters(3, 1);
    assert_eq!(
        vm.run_scheduled_etf("side_probe", "remind", &[])
            .expect("remind"),
        minority_partition(),
        "a branch turn scheduled a main reminder"
    );

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock");
    host.quorum().renew(2, now.as_millis() as u64);
    let splitter = {
        let host = Arc::clone(&host);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            host.quorum().set_voters(3, 1);
        })
    };
    let outcome = vm
        .run_scheduled_etf("side_probe", "nested_after_split", &[])
        .expect("nested_after_split");
    splitter.join().expect("splitter");
    assert_eq!(
        outcome,
        ExecOutcome::Value(Term::Tuple(vec![
            Term::Tuple(vec![
                Term::Atom(Atom::known("error")),
                Term::Atom(Atom::known("minority_partition")),
            ]),
            Term::Atom(Atom::known("napped")),
        ])),
    );
}

const HUGE_PROBE_ERL: &str = r#"
-module(huge_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).
-export([register/1, huge/0, huge_ok/0, get/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(huge, _From, _S) -> {error, binary:copy(<<1>>, 64 * 1024 * 1024)};
handle_call(huge_ok, _From, S) -> {reply, binary:copy(<<1>>, 64 * 1024 * 1024), S + 1};
handle_call(get, _From, S) -> {reply, S}.

register(Dir) ->
    dreamvm_grain:register_type(huge_probe, #{durability => journal, storage_dir => Dir}).

huge() -> dreamvm_grain:call({huge_probe, <<"h">>}, huge, #{request_id => 77, timeout => 60000}).

huge_ok() ->
    dreamvm_grain:call({huge_probe, <<"h">>}, huge_ok, #{request_id => 78, timeout => 60000}).

get() -> dreamvm_grain:call({huge_probe, <<"h">>}, get).
"#;

/// A failed call whose error reply is too large for the journal fails with
/// `{error, reply_too_large}` instead, which is stored for retries, so the grain still
/// activates.
#[test]
fn beam_oversized_error_reply_is_replaced_by_one_that_fits() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("huge_probe", HUGE_PROBE_ERL)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let wal_dir = tmp.path().join("wal");
    let registered = vm
        .run_scheduled_etf(
            "huge_probe",
            "register",
            &[Term::Binary(
                wal_dir.to_str().expect("utf-8").as_bytes().to_vec(),
            )],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );
    let too_large = || {
        ExecOutcome::Value(Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("reply_too_large")),
        ]))
    };

    assert_eq!(
        vm.run_scheduled_etf("huge_probe", "huge", &[])
            .expect("huge"),
        too_large()
    );
    host.evict_without_passivate_blocking(
        &GrainKey::from_static("huge_probe", "h"),
        Duration::from_secs(2),
    )
    .expect("evict");
    assert_eq!(eval_int(&mut vm, "huge_probe", "get"), 0, "reactivates");
    assert_eq!(
        vm.run_scheduled_etf("huge_probe", "huge", &[])
            .expect("retry"),
        too_large(),
        "the retry gets the stored reply"
    );
}

/// A call whose successful reply is too large for the journal fails with
/// `{error, reply_too_large}` and drops its state change, instead of leaving an open turn
/// that every reactivation would resume and fail again.
#[test]
fn beam_oversized_reply_fails_its_call() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("huge_probe", HUGE_PROBE_ERL)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let wal_dir = tmp.path().join("wal");
    let registered = vm
        .run_scheduled_etf(
            "huge_probe",
            "register",
            &[Term::Binary(
                wal_dir.to_str().expect("utf-8").as_bytes().to_vec(),
            )],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );
    let too_large = || {
        ExecOutcome::Value(Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("reply_too_large")),
        ]))
    };

    assert_eq!(
        vm.run_scheduled_etf("huge_probe", "huge_ok", &[])
            .expect("huge_ok"),
        too_large()
    );
    assert_eq!(eval_int(&mut vm, "huge_probe", "get"), 0, "state dropped");
    host.evict_without_passivate_blocking(
        &GrainKey::from_static("huge_probe", "h"),
        Duration::from_secs(2),
    )
    .expect("evict");
    assert_eq!(eval_int(&mut vm, "huge_probe", "get"), 0, "reactivates");
    assert_eq!(
        vm.run_scheduled_etf("huge_probe", "huge_ok", &[])
            .expect("retry"),
        too_large(),
        "the retry gets the stored reply"
    );
}

const JOURNAL_FAIL_PROBE_ERL: &str = r#"
-module(journal_fail_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).
-export([register/0, ping/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(ping, _From, S) -> {reply, S + 1, S + 1}.

register() -> dreamvm_grain:register_type(journal_fail_probe, #{durability => journal}).

ping() -> dreamvm_grain:call({journal_fail_probe, <<"j">>}, ping, 3000).
"#;

/// A turn whose `TurnStart` cannot be written fails its caller with the storage error at
/// once, rather than leaving it waiting for its call timeout, and the next call runs on a
/// fresh activation.
#[test]
fn beam_failed_turn_start_answers_its_caller() {
    use dreamvm_core_actor::grain::{FaultAction, FaultOp};

    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[("journal_fail_probe", JOURNAL_FAIL_PROBE_ERL)],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    host.set_default_store(store.clone());
    assert_eval_ok(&mut vm, "journal_fail_probe", "register");

    store.faults().inject(
        Some(FaultOp::AppendJournal),
        Some(GrainKey::from_static("journal_fail_probe", "j")),
        1,
        FaultAction::FailIo("turn start lost".into()),
    );
    let started = std::time::Instant::now();
    let failed = vm
        .run_scheduled_etf("journal_fail_probe", "ping", &[])
        .expect("ping");
    let ExecOutcome::Value(Term::Tuple(items)) = &failed else {
        panic!("expected an error tuple, got {failed:?}");
    };
    assert_eq!(items[0], Term::Atom(Atom::known("error")), "{failed:?}");
    assert!(
        matches!(&items[1], Term::Tuple(reason) if reason[0] == Term::Atom(Atom::known("storage_error"))),
        "the caller gets the storage error: {failed:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the caller waited for its timeout"
    );
    assert_eq!(eval_int(&mut vm, "journal_fail_probe", "ping"), 1);
}

const ACTIVATE_FAIL_PROBE_ERL: &str = r#"
-module(activate_fail_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).
-export([register/0, call/1]).

activate(<<"custom">>, _) -> {error, {quota_exhausted, 3}};
activate(<<"bad_schema">>, _) -> {error, {newer_schema, -1, 2}};
activate(<<"huge">>, _) -> {error, 1 bsl 524288}.

handle_call(ping, _From, S) -> {reply, pong, S}.

register() -> dreamvm_grain:register_type(activate_fail_probe, #{}).

call(Id) -> dreamvm_grain:call({activate_fail_probe, Id}, ping, 3000).
"#;

/// An activation failure without its own error keeps the callback's reason in the
/// message, including a schema-shaped reason whose schemas are out of range.
#[test]
fn beam_activation_failure_keeps_its_reason() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[("activate_fail_probe", ACTIVATE_FAIL_PROBE_ERL)],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    host.set_default_store(Arc::new(InMemoryGrainStore::new()));
    assert_eval_ok(&mut vm, "activate_fail_probe", "register");

    for (id, reason) in [
        ("custom", "{quota_exhausted,3}"),
        ("bad_schema", "{newer_schema,-1,2}"),
        ("huge", "<reason too large>"),
    ] {
        let outcome = vm
            .run_scheduled_etf(
                "activate_fail_probe",
                "call",
                &[Term::Binary(id.as_bytes().to_vec())],
            )
            .expect("call");
        assert_eq!(
            outcome,
            ExecOutcome::Value(Term::Tuple(vec![
                Term::Atom(Atom::known("error")),
                Term::Tuple(vec![
                    Term::Atom(Atom::known("handoff_failed")),
                    Term::Binary(format!("BEAM grain activation failed: {reason}").into_bytes()),
                ]),
            ])),
            "{id}"
        );
    }
}

/// A BEAM branch activation whose branch write fails stops, so the next turn starts from
/// the stored branch instead of the failed turn's state.
#[test]
fn beam_branch_activation_stops_after_a_failed_branch_write() {
    use dreamvm_core_actor::grain::{FaultAction, FaultOp};

    let tmp = tempfile::tempdir().expect("tempdir");
    let counter_erl = heal_counter_erl("branch_fail_counter");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("branch_fail_counter", &counter_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    host.set_default_store(store.clone());
    let registered = vm
        .run_scheduled_etf(
            "heal_driver",
            "register",
            &[
                Term::Atom(Atom::known("branch_fail_counter")),
                Term::Atom(Atom::known("snapshot")),
            ],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );

    host.quorum().set_voters(3, 1);
    assert_eq!(heal_call(&mut vm, "branch_fail_counter", "add", 40), Ok(40));
    store.faults().inject(
        Some(FaultOp::PutBranch),
        Some(GrainKey::from_static("branch_fail_counter", "api")),
        1,
        FaultAction::FailIo("branch write failed".into()),
    );
    assert!(heal_call(&mut vm, "branch_fail_counter", "add", 5).is_err());
    assert_eq!(
        heal_call(&mut vm, "branch_fail_counter", "add", 1),
        Ok(41),
        "the next turn starts from the stored branch"
    );
}

const REMINDER_COLLIDE_ERL: &str = r#"
-module(reminder_collide).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_reminder/2]).
-export([register/0, arm/0, hits/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(arm, _From, S) ->
    Due = erlang:system_time(millisecond),
    {ok, Id} = dreamvm_grain:schedule_reminder(t, {one_shot, Due}, tick),
    {reply, {Id, Due}, S};
handle_call(hits, _From, S) -> {reply, S, S}.

handle_reminder(_Reminder, S) -> {ok, S + 1}.

register() -> dreamvm_grain:register_type(reminder_collide, #{durability => journal}).

%% Calls whose request IDs are the reminder's own numbers.
arm() ->
    {Id, Due} = dreamvm_grain:call({reminder_collide, <<"r">>}, arm),
    Rotated = ((Id bsl 64) bor (Id bsr 64)) band ((1 bsl 128) - 1),
    0 = dreamvm_grain:call({reminder_collide, <<"r">>}, hits, #{request_id => Rotated bxor Due}),
    0 = dreamvm_grain:call({reminder_collide, <<"r">>}, hits, #{request_id => Id}),
    0 = dreamvm_grain:call({reminder_collide, <<"r">>}, hits, #{request_id => Due}),
    ok.

hits() -> dreamvm_grain:call({reminder_collide, <<"r">>}, hits).
"#;

/// A call whose request ID equals a reminder's own numbers does not stand in for the
/// reminder's occurrence: the reminder still runs.
#[test]
fn beam_call_request_ids_do_not_suppress_a_reminder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("reminder_collide", REMINDER_COLLIDE_ERL)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    host.set_default_store(Arc::new(InMemoryGrainStore::new()));
    assert_eval_ok(&mut vm, "reminder_collide", "register");
    assert_eval_ok(&mut vm, "reminder_collide", "arm");
    assert_eq!(host.tick_due_reminders(now_epoch_ms() + 100), 1);
    assert_eq!(eval_int(&mut vm, "reminder_collide", "hits"), 1);
}

const WIDE_SEQ_ERL: &str = r#"
-module(wide_seq).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, upcast_entry/2]).
-export([register/0, rewrite/0, add/1, get/1]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call({add, N}, _From, S) -> {reply, S + N, S + N};
handle_call(get, _From, S) -> {reply, S, S}.

upcast_entry(1, {plus, N}) -> {ok, {add, N}}.

register() ->
    dreamvm_grain:register_type(wide_seq, #{durability => journal, schema => 2}).

rewrite() ->
    {ok, _} = dreamvm_grain:rewrite(wide_seq),
    ok.

add(Id) -> dreamvm_grain:call({wide_seq, Id}, {add, 1}).

get(Id) -> dreamvm_grain:call({wide_seq, Id}, get).
"#;

/// Journal turn sequences use the full `u64` range: a turn at `1 << 63` replays when its
/// grain activates and survives a schema rewrite, and later turns follow it.
#[test]
fn beam_replay_and_rewrite_keep_wide_turn_sequences() {
    use dreamvm_core_actor::grain::{GrainStorageAdapter, JournalRecord, JournalTurnKind};

    const WIDE: u64 = 1 << 63;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("wide_seq", WIDE_SEQ_ERL)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    let plus_five = Term::Tuple(vec![Term::Atom(Atom::known("plus")), Term::SmallInteger(5)]);
    for id in ["replayed", "rewritten"] {
        let key = GrainKey::from_static("wide_seq", id);
        let loaded = store.fence_bump_and_load(&key, 0).expect("fence");
        store
            .append_journal(
                &key,
                loaded.epoch,
                &[
                    JournalRecord::TurnStart {
                        turn_seq: WIDE,
                        schema: 1,
                        request_id: None,
                        kind: JournalTurnKind::Call,
                        payload: erly_etf::encode_with_prefix(&plus_five),
                    },
                    JournalRecord::TurnCommit {
                        turn_seq: WIDE,
                        reply_bytes: erly_etf::encode_with_prefix(&Term::SmallInteger(5)),
                    },
                ],
            )
            .expect("seed journal");
    }
    host.set_default_store(store);
    assert_eval_ok(&mut vm, "wide_seq", "register");
    let call = |vm: &mut VmIsolate, func: &str, id: &str| {
        vm.run_scheduled_etf("wide_seq", func, &[Term::Binary(id.as_bytes().to_vec())])
            .expect(func)
    };

    assert_eq!(
        call(&mut vm, "get", "replayed"),
        ExecOutcome::Value(Term::SmallInteger(5)),
        "replayed at activation"
    );
    assert_eq!(
        call(&mut vm, "add", "replayed"),
        ExecOutcome::Value(Term::SmallInteger(6)),
        "a later turn"
    );
    assert_eval_ok(&mut vm, "wide_seq", "rewrite");
    assert_eq!(
        call(&mut vm, "get", "rewritten"),
        ExecOutcome::Value(Term::SmallInteger(5)),
        "rewritten, then replayed"
    );
}

const STORED_REMINDER_PROBE_ERL: &str = r#"
-module(stored_reminder_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_reminder/2]).
-export([register/0, due/1]).

activate(_Id, fresh) -> {ok, none};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(due, _From, S) -> {reply, S, S}.

handle_reminder(#{due_epoch_ms := Due}, _S) -> {ok, Due}.

register() ->
    dreamvm_grain:register_type(stored_reminder_probe, #{durability => journal}).

due(Id) -> dreamvm_grain:call({stored_reminder_probe, Id}, due).
"#;

/// Stored reminders whose payload cannot be read, or whose due time needs the full `u64`
/// range: the unreadable one fails before its turn is journaled, and the wide due time
/// reaches the callback exactly, live and when the turn replays.
#[test]
fn beam_stored_reminders_start_or_fail_cleanly() {
    use dreamvm_core_actor::grain::{
        GrainStorageAdapter, JournalRecord, JournalTurnKind, ReminderId, ReminderRecord,
        ReminderSchedule,
    };

    const WIDE_DUE: u64 = 1 << 63;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[("stored_reminder_probe", STORED_REMINDER_PROBE_ERL)],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    let unreadable = GrainKey::from_static("stored_reminder_probe", "unreadable");
    let wide = GrainKey::from_static("stored_reminder_probe", "wide");
    for (key, id, due, payload) in [
        (&unreadable, 1, 1, vec![0xFF]),
        (
            &wide,
            2,
            WIDE_DUE,
            erly_etf::encode_with_prefix(&Term::Atom(Atom::known("tick"))),
        ),
    ] {
        let loaded = store.fence_bump_and_load(key, 0).expect("fence");
        store
            .put_reminder(
                key,
                loaded.epoch,
                &ReminderRecord {
                    reminder_id: ReminderId(id),
                    name: "r".into(),
                    schedule: ReminderSchedule::OneShot { due_epoch_ms: due },
                    payload,
                },
            )
            .expect("seed reminder");
    }
    host.set_default_store(store.clone());
    assert_eval_ok(&mut vm, "stored_reminder_probe", "register");
    assert_eq!(host.tick_due_reminders(u64::MAX), 2);

    let due = |vm: &mut VmIsolate, id: &str| {
        vm.run_scheduled_etf(
            "stored_reminder_probe",
            "due",
            &[Term::Binary(id.as_bytes().to_vec())],
        )
        .expect("due")
    };
    let wide_due = ExecOutcome::Value(Term::BigInt(erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: WIDE_DUE.to_le_bytes().to_vec(),
    }));
    assert_eq!(due(&mut vm, "wide"), wide_due, "live delivery");
    assert_eq!(
        due(&mut vm, "unreadable"),
        ExecOutcome::Value(Term::Atom(Atom::known("none"))),
        "the unreadable reminder never ran"
    );
    let journal = store
        .fence_bump_and_load(&unreadable, 0)
        .expect("load")
        .journal;
    assert!(
        !journal.iter().any(|r| matches!(
            r,
            JournalRecord::TurnStart {
                kind: JournalTurnKind::Reminder,
                ..
            }
        )),
        "the unreadable reminder's turn was journaled: {journal:?}"
    );

    host.evict_without_passivate_blocking(&wide, Duration::from_secs(2))
        .expect("evict");
    assert_eq!(due(&mut vm, "wide"), wide_due, "replayed");
}

const ACTIVATION_PROBE_ERL: &str = r#"
-module(activation_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_reminder/2]).
-export([register/0, unreadable/0, arm_wide/0]).

activate(_Id, fresh) -> {ok, none};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(arm_wide, _From, S) ->
    {ok, _} = dreamvm_grain:schedule_reminder(wide, {one_shot, 1 bsl 63}, tick),
    {ok, _} = dreamvm_grain:schedule_reminder(wide_repeat, {repeating, 1 bsl 63, 1000}, tick),
    {reply, ok, S};
handle_call(read, _From, S) -> {reply, S, S}.

handle_reminder(_Reminder, S) -> {ok, S}.

register() ->
    dreamvm_grain:register_type(activation_probe, #{durability => journal}).

%% A failed activation keeps no process slot reserved.
unreadable() ->
    Before = erlang:system_info(process_count),
    {error, {storage_error, _}} = dreamvm_grain:call({activation_probe, <<"bad">>}, read),
    Before = erlang:system_info(process_count),
    ok.

arm_wide() -> dreamvm_grain:call({activation_probe, <<"wide">>}, arm_wide).
"#;

/// An activation whose stored journal cannot be replayed fails without leaving its
/// directory entry, a reserved process slot or a second copy of its stored reminder
/// behind, and BEAM reminders accept due times above the signed 64-bit range like stored
/// and Rust reminders do.
#[test]
fn beam_activation_failure_and_wide_reminder_due_times() {
    use dreamvm_core_actor::grain::{
        GrainStorageAdapter, JournalRecord, ReminderId, ReminderRecord, ReminderSchedule,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("activation_probe", ACTIVATION_PROBE_ERL)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    let store = Arc::new(InMemoryGrainStore::new());
    let bad = GrainKey::from_static("activation_probe", "bad");
    let loaded = store.fence_bump_and_load(&bad, 0).expect("fence");
    // A commit with no turn started: replay refuses it.
    store
        .append_journal(
            &bad,
            loaded.epoch,
            &[JournalRecord::TurnCommit {
                turn_seq: 1,
                reply_bytes: Vec::new(),
            }],
        )
        .expect("seed journal");
    store
        .put_reminder(
            &bad,
            loaded.epoch,
            &ReminderRecord {
                reminder_id: ReminderId(1),
                name: "later".into(),
                schedule: ReminderSchedule::OneShot {
                    due_epoch_ms: u64::MAX,
                },
                payload: Vec::new(),
            },
        )
        .expect("seed reminder");
    host.set_default_store(store);
    assert_eval_ok(&mut vm, "activation_probe", "register");
    assert_eq!(host.info().active_reminders, 1);

    assert_eval_ok(&mut vm, "activation_probe", "unreadable");
    assert_eq!(host.directory().lookup(&bad), None);
    assert_eval_ok(&mut vm, "activation_probe", "unreadable");
    assert_eq!(host.info().active_reminders, 1);

    assert_eval_ok(&mut vm, "activation_probe", "arm_wide");
    assert_eq!(host.info().active_reminders, 3);
}

/// A storage adapter that reads host statistics while it lists a grain's branches and, when
/// `registers` is set, registers a grain type while it lists stored reminders.
struct InfoReadingStore {
    inner: InMemoryGrainStore,
    host: std::sync::OnceLock<Arc<GrainHost>>,
    registers: bool,
}

mod info_reading_store {
    use dreamvm_core_actor::grain::{
        BranchRecord, GrainKey, GrainStorageAdapter, JournalRecord, ListKeysPage,
        LoadedGrainRecord, ReminderId, ReminderRecord, RewriteLoadOutcome, SnapshotRecord,
        StorageError,
    };
    use erly_symbols::Atom;

    use super::InfoReadingStore;

    impl GrainStorageAdapter for InfoReadingStore {
        fn store_id(&self) -> dreamvm_core_actor::grain::StoreId {
            self.inner.store_id()
        }

        fn current_epoch(&self, key: &GrainKey) -> Result<u64, StorageError> {
            GrainStorageAdapter::current_epoch(&self.inner, key)
        }

        fn claim_fence(&self, key: &GrainKey, epoch: u64) -> Result<(), StorageError> {
            self.inner.claim_fence(key, epoch)
        }

        fn fence_bump_and_load(
            &self,
            key: &GrainKey,
            min_next_epoch: u64,
        ) -> Result<LoadedGrainRecord, StorageError> {
            self.inner.fence_bump_and_load(key, min_next_epoch)
        }
        fn put_snapshot(
            &self,
            key: &GrainKey,
            epoch: u64,
            snapshot: &SnapshotRecord,
            prune_journal_through: u64,
        ) -> Result<(), StorageError> {
            self.inner
                .put_snapshot(key, epoch, snapshot, prune_journal_through)
        }
        fn replace_snapshot_and_journal(
            &self,
            key: &GrainKey,
            epoch: u64,
            snapshot: Option<&SnapshotRecord>,
            journal: &[JournalRecord],
        ) -> Result<(), StorageError> {
            self.inner
                .replace_snapshot_and_journal(key, epoch, snapshot, journal)
        }
        fn append_journal(
            &self,
            key: &GrainKey,
            epoch: u64,
            records: &[JournalRecord],
        ) -> Result<(), StorageError> {
            self.inner.append_journal(key, epoch, records)
        }
        fn put_reminder(
            &self,
            key: &GrainKey,
            epoch: u64,
            reminder: &ReminderRecord,
        ) -> Result<(), StorageError> {
            self.inner.put_reminder(key, epoch, reminder)
        }
        fn ack_or_advance_reminder(
            &self,
            key: &GrainKey,
            epoch: u64,
            reminder_id: ReminderId,
            expected_due_epoch_ms: u64,
            next_due_ms: Option<u64>,
        ) -> Result<bool, StorageError> {
            self.inner.ack_or_advance_reminder(
                key,
                epoch,
                reminder_id,
                expected_due_epoch_ms,
                next_due_ms,
            )
        }

        fn fence_bump_and_load_if_rewrite_needed(
            &self,
            key: &GrainKey,
            target_schema: u32,
            min_next_epoch: u64,
        ) -> Result<RewriteLoadOutcome, StorageError> {
            self.inner
                .fence_bump_and_load_if_rewrite_needed(key, target_schema, min_next_epoch)
        }

        fn fence_bump_and_snapshot_if_epoch(
            &self,
            key: &GrainKey,
            expected_from_epoch: u64,
            new_epoch: u64,
            prune_through: u64,
            snapshot: &SnapshotRecord,
        ) -> Result<(), StorageError> {
            self.inner.fence_bump_and_snapshot_if_epoch(
                key,
                expected_from_epoch,
                new_epoch,
                prune_through,
                snapshot,
            )
        }

        fn cancel_reminder(
            &self,
            key: &GrainKey,
            epoch: u64,
            reminder_id: ReminderId,
            receipt: Option<&dreamvm_core_actor::grain::CancelReceipt<'_>>,
        ) -> Result<bool, StorageError> {
            self.inner.cancel_reminder(key, epoch, reminder_id, receipt)
        }
        fn list_shard_reminders(
            &self,
            shard_idx: usize,
            shard_count: usize,
        ) -> Result<Vec<(GrainKey, ReminderRecord)>, StorageError> {
            if self.registers
                && let Some(host) = self.host.get()
            {
                host.register_sync_grain::<super::SyncPricingGrain>(std::sync::Arc::new(
                    super::InMemoryGrainStore::new(),
                ))
                .map_err(|err| StorageError::Io(err.to_string()))?;
            }
            self.inner.list_shard_reminders(shard_idx, shard_count)
        }
        fn put_branch(&self, key: &GrainKey, branch: &BranchRecord) -> Result<(), StorageError> {
            self.inner.put_branch(key, branch)
        }
        fn list_branches(&self, key: &GrainKey) -> Result<Vec<BranchRecord>, StorageError> {
            if let Some(host) = self.host.get() {
                let _ = host.info();
            }
            self.inner.list_branches(key)
        }
        fn merge_branches(
            &self,
            key: &GrainKey,
            epoch: u64,
            snapshot: Option<(&SnapshotRecord, u64)>,
            merged: &[BranchRecord],
        ) -> Result<(), StorageError> {
            self.inner.merge_branches(key, epoch, snapshot, merged)
        }
        fn has_state(&self, key: &GrainKey) -> Result<bool, StorageError> {
            self.inner.has_state(key)
        }
        fn purge_grain(&self, key: &GrainKey) -> Result<bool, StorageError> {
            self.inner.purge_grain(key)
        }
        fn list_keys_by_type(
            &self,
            grain_type: &Atom,
            cursor: u64,
            limit: usize,
        ) -> Result<ListKeysPage, StorageError> {
            self.inner.list_keys_by_type(grain_type, cursor, limit)
        }
    }
}

/// A storage adapter may read the host's statistics while a BEAM grain activates.
#[test]
fn beam_activation_lets_storage_read_host_info() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let counter_erl = heal_counter_erl("info_reading_counter");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("info_reading_counter", &counter_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = vm.grain_host();
    let store = Arc::new(InfoReadingStore {
        inner: InMemoryGrainStore::new(),
        host: std::sync::OnceLock::new(),
        registers: false,
    });
    let _ = store.host.set(Arc::clone(&host));
    host.set_default_store(store);
    let registered = vm
        .run_scheduled_etf(
            "heal_driver",
            "register",
            &[
                Term::Atom(Atom::known("info_reading_counter")),
                Term::Atom(Atom::known("snapshot")),
            ],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );
    assert_eq!(heal_call(&mut vm, "info_reading_counter", "add", 5), Ok(5));
}

/// A storage adapter may register another grain type while a type registers with it, from
/// Rust or from Erlang.
#[test]
fn registering_a_type_lets_its_store_register_another() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let counter_erl = heal_counter_erl("registering_store_counter");
    let ebin = compile_erl_batch(
        tmp.path(),
        &[
            ("registering_store_counter", &counter_erl),
            ("heal_driver", HEAL_DRIVER_ERL),
        ],
    );
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = vm.grain_host();
    let store = Arc::new(InfoReadingStore {
        inner: InMemoryGrainStore::new(),
        host: std::sync::OnceLock::new(),
        registers: true,
    });
    let _ = store.host.set(Arc::clone(&host));

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    {
        let host = Arc::clone(&host);
        let store = Arc::clone(&store);
        std::thread::spawn(move || {
            let _ = done_tx.send(host.register_sync_grain::<SyncPricingGrain>(store));
        });
    }
    assert_eq!(
        done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the Rust registration returned"),
        Ok(())
    );

    host.set_default_store(store);
    let registered = vm
        .run_scheduled_etf(
            "heal_driver",
            "register",
            &[
                Term::Atom(Atom::known("registering_store_counter")),
                Term::Atom(Atom::known("snapshot")),
            ],
        )
        .expect("register");
    assert!(
        matches!(registered, ExecOutcome::Value(Term::Atom(ref a)) if a.as_str() == "ok"),
        "{registered:?}"
    );
}

#[test]
fn dreamvm_grain_exports_its_documented_functions() {
    let source = r#"
-module(grain_exports_probe).
-export([run/0]).

run() ->
    Exports = lists:sort(dreamvm_grain:module_info(exports)),
    Expected = lists:sort([
        {await_passivation, 1},
        {await_passivation, 2},
        {register_type, 1},
        {register_type, 2},
        {call, 2},
        {call, 3},
        {cast, 2},
        {state, 0},
        {put_state, 1},
        {persist, 0},
        {persist, 1},
        {effect, 2},
        {schedule_reminder, 3},
        {cancel_reminder, 1},
        {passivate, 0},
        {passivate, 2},
        {drain, 1},
        {rewrite, 1},
        {info, 0},
        {info, 1},
        {behaviour_info, 1},
        {module_info, 0},
        {module_info, 1}
    ]),
    case Exports =:= Expected of
        true -> ok;
        false -> {unexpected_exports, Exports}
    end.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("grain_exports_probe", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    assert_eval_ok(&mut vm, "grain_exports_probe", "run");
}

#[test]
fn beam_call_timeout_cancels_and_leaves_caller_mailbox_clean() {
    let source = r#"
-module(timeout_mailbox_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, run/0]).

activate(_Id, _Restored) -> {ok, 0}.

handle_call(slow, _From, S) ->
    receive after 80 -> ok end,
    {reply, {late, S + 1}, S + 1};
handle_call(get, _From, S) ->
    {reply, S}.

run() ->
    ok = dreamvm_grain:register_type(timeout_mailbox_probe, #{durability => none}),
    0 = dreamvm_grain:call({timeout_mailbox_probe, <<"k">>}, get),
    {error, timeout} = dreamvm_grain:call({timeout_mailbox_probe, <<"k">>}, slow, 15),
    %% Wait past the slow grain's completion so any uncancelled late reply would arrive.
    receive after 150 -> ok end,
    {message_queue_len, 0} = erlang:process_info(self(), message_queue_len),
    ok.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("timeout_mailbox_probe", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    assert_eval_ok(&mut vm, "timeout_mailbox_probe", "run");
}

/// Only a call whose deadline passed reaches BEAM as `{error, timeout}`; a grain's own
/// error keeps its reason even when its text mentions a timeout.
#[test]
fn beam_caller_tells_a_call_timeout_from_a_grain_error() {
    struct TimeoutTextGrain;

    impl SyncGrainSpec for TimeoutTextGrain {
        const GRAIN_TYPE: &'static str = "timeout_text_grain";
        const OPTIONS: GrainOptions = GrainOptions::single();

        type Key = String;
        type State = ();
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) {}

        fn handle_call(_req: i64, _ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
            Err(GrainError::HandoffFailed("handoff timed out".into()))
        }
    }

    let source = r#"
-module(timeout_cause_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, run/0]).

activate(_Id, _Restored) -> {ok, 0}.

handle_call(slow, _From, S) ->
    receive after 200 -> ok end,
    {reply, late, S}.

run() ->
    {error, {handoff_failed, <<"handoff timed out">>}} =
        dreamvm_grain:call({timeout_text_grain, <<"k">>}, 1),
    ok = dreamvm_grain:register_type(timeout_cause_probe, #{durability => none}),
    {error, timeout} = dreamvm_grain:call({timeout_cause_probe, <<"k">>}, slow, 20),
    ok.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("timeout_cause_probe", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    host.register_sync_grain::<TimeoutTextGrain>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    assert_eval_ok(&mut vm, "timeout_cause_probe", "run");
}

#[test]
fn beam_cast_after_actor_exit_retries_and_delivers_to_new_activation() {
    let source = r#"
-module(cast_retry_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_cast/2, run/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(get, _From, S) -> {reply, S}.

handle_cast({add, N}, S) -> {noreply, S + N}.

run() ->
    ok = dreamvm_grain:register_type(cast_retry_probe, #{durability => none}),
    0 = dreamvm_grain:call({cast_retry_probe, <<"k">>}, get),
    Pid = maps:get(pid, dreamvm_grain:info({cast_retry_probe, <<"k">>})),
    Ref = erlang:monitor(process, Pid),
    erlang:exit(Pid, kill),
    receive {'DOWN', Ref, process, Pid, _} -> ok after 1000 -> error(no_down) end,
    ok = dreamvm_grain:cast({cast_retry_probe, <<"k">>}, {add, 42}),
    42 = dreamvm_grain:call({cast_retry_probe, <<"k">>}, get),
    ok.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("cast_retry_probe", source)]);
    let mut vm = new_core_vm_with_ebin(&ebin, None);
    assert_eval_ok(&mut vm, "cast_retry_probe", "run");
}

#[test]
fn beam_sync_grain_call_offloads_off_single_scheduler_thread() {
    use std::sync::atomic::{AtomicBool, Ordering};

    static GATE_OPEN: AtomicBool = AtomicBool::new(false);
    static CALL_ENTERED: AtomicBool = AtomicBool::new(false);
    GATE_OPEN.store(false, Ordering::SeqCst);
    CALL_ENTERED.store(false, Ordering::SeqCst);

    struct GatedSyncGrain;

    impl SyncGrainSpec for GatedSyncGrain {
        const GRAIN_TYPE: &'static str = "gated_sync_offload";
        const OPTIONS: GrainOptions = GrainOptions::single();

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
            CALL_ENTERED.store(true, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while !GATE_OPEN.load(Ordering::Acquire) {
                if std::time::Instant::now() >= deadline {
                    return Err(GrainError::HandoffFailed("gate timed out".into()));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(ctx.update(|s| {
                *s += delta;
                *s
            }))
        }
    }

    let source = r#"
-module(single_sched_offload_probe).
-export([run/0]).

run() ->
    Parent = self(),
    Caller = spawn(fun() ->
        Res = dreamvm_grain:call({gated_sync_offload, <<"k">>}, 11, 4000),
        Parent ! {sync_res, Res}
    end),
    %% Sibling BEAM processes MUST continue executing on the single scheduler thread
    %% while `Caller` awaits the off-scheduler `SyncGrainSpec` call!
    Sibling = spawn(fun() ->
        Parent ! sibling_ran
    end),
    receive sibling_ran -> ok after 1000 -> error({scheduler_blocked, Sibling, Caller}) end,
    receive
        {sync_res, 11} -> ok;
        {sync_res, Other} -> {unexpected, Other}
    after 4000 ->
        error(sync_call_timeout)
    end.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("single_sched_offload_probe", source)]);
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let mut dirs = otp.ebin_dirs().expect("OTP ebin dirs");
    dirs.push(ebin.clone());
    let mut vm = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 1,
        multi_threaded: true,
        ..VmIsolateConfig::default()
    });
    vm.enable_real_time_clock();
    vm.configure_code_path(CodePath::from_dirs(dirs));
    vm.preload_boot_support_modules()
        .expect("preload boot support modules");
    vm.load_file(ebin.join("single_sched_offload_probe.beam"))
        .expect("load probe");
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    host.register_sync_grain::<GatedSyncGrain>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");

    let unblocker = std::thread::spawn(|| {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !CALL_ENTERED.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(40));
        GATE_OPEN.store(true, Ordering::Release);
    });

    assert_eval_ok(&mut vm, "single_sched_offload_probe", "run");
    unblocker.join().expect("unblocker joined");
}

#[test]
fn beam_journal_grain_auto_compacts_at_max_journal_entries_before_snapshot() {
    let source = r#"
-module(beam_auto_compact_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, setup/0, run_two/0, run_third/0, read/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call({add, N}, _From, S) ->
    S1 = S + N,
    {reply, S1, S1};
handle_call(get, _From, S) ->
    {reply, S}.

setup() ->
    ok = dreamvm_grain:register_type(beam_auto_compact_grain, #{
        durability => journal,
        max_journal_entries_before_snapshot => 3
    }),
    ok.

run_two() ->
    10 = dreamvm_grain:call({beam_auto_compact_grain, <<"k1">>}, {add, 10}),
    30 = dreamvm_grain:call({beam_auto_compact_grain, <<"k1">>}, {add, 20}),
    ok.

run_third() ->
    35 = dreamvm_grain:call({beam_auto_compact_grain, <<"k1">>}, {add, 5}),
    ok.

read() ->
    35 = dreamvm_grain:call({beam_auto_compact_grain, <<"k1">>}, get),
    ok.
"#;
    use dreamvm_core_actor::grain::{FsWalGrainStore, GrainStorageAdapter};
    let tmp = tempfile::tempdir().expect("tempdir");
    let wal_dir = tmp.path().join("wal");
    let store = Arc::new(FsWalGrainStore::open(&wal_dir).expect("open FsWalGrainStore"));
    let ebin = compile_erl_batch(tmp.path(), &[("beam_auto_compact_grain", source)]);
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let mut dirs = otp.ebin_dirs().expect("OTP ebin dirs");
    dirs.push(ebin.clone());
    let mut vm = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 2,
        multi_threaded: true,
        ..VmIsolateConfig::default()
    });
    vm.enable_real_time_clock();
    vm.configure_code_path(CodePath::from_dirs(dirs));
    vm.preload_boot_support_modules()
        .expect("preload boot support modules");
    vm.load_file(ebin.join("beam_auto_compact_grain.beam"))
        .expect("load grain");
    let host = GrainHost::get_or_init_for_atoms(vm.atoms());
    host.set_default_store(Arc::clone(&store) as Arc<dyn GrainStorageAdapter>);

    assert_eval_ok(&mut vm, "beam_auto_compact_grain", "setup");
    assert_eval_ok(&mut vm, "beam_auto_compact_grain", "run_two");

    // Third journaled turn reaches max_journal_entries_before_snapshot = 3 and auto-compacts.
    assert_eval_ok(&mut vm, "beam_auto_compact_grain", "run_third");

    // Evict without passivate so the next read wakes purely from the auto-compacted snapshot.
    let key = GrainKey::from_static("beam_auto_compact_grain", b"k1");
    host.evict_without_passivate_blocking(&key, Duration::from_secs(5))
        .expect("evict");

    let loaded = store.fence_bump_and_load(&key, 1).expect("inspect store");
    assert!(
        loaded.snapshot.is_some(),
        "auto-compaction must persist a fenced snapshot at threshold"
    );
    assert!(
        loaded.journal.is_empty(),
        "auto-compaction must prune journal entries through committed snapshot turn"
    );

    assert_eval_ok(&mut vm, "beam_auto_compact_grain", "read");
}

#[test]
fn beam_concurrent_grain_registration_and_calls_load_host_module_once() {
    let source = r#"
-module(concurrent_host_load_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, run/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call({inc, N}, _From, S) ->
    S1 = S + N,
    {reply, S1, S1}.

run() ->
    Parent = self(),
    Workers = [
        spawn(fun() ->
            ok = dreamvm_grain:register_type(concurrent_host_load_grain, #{}),
            Id = integer_to_binary(I),
            V = dreamvm_grain:call({concurrent_host_load_grain, Id}, {inc, I}, 5000),
            Parent ! {done, I, V}
        end)
        || I <- lists:seq(1, 16)
    ],
    Results = [
        receive
            {done, I, I} -> ok;
            {done, I, Other} -> {bad_reply, I, Other}
        after 5000 ->
            {timeout, I}
        end
        || I <- lists:seq(1, length(Workers))
    ],
    true = lists:all(fun(R) -> R =:= ok end, Results),
    true = erlang:module_loaded('__dreamvm_grain_host'),
    false = erlang:check_old_code('__dreamvm_grain_host'),
    ok.
"#;
    let tmp = tempfile::tempdir().expect("tempdir");
    let ebin = compile_erl_batch(tmp.path(), &[("concurrent_host_load_grain", source)]);
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let mut dirs = otp.ebin_dirs().expect("OTP ebin dirs");
    dirs.push(ebin.clone());
    let mut vm = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 4,
        multi_threaded: true,
        ..VmIsolateConfig::default()
    });
    vm.enable_real_time_clock();
    vm.configure_code_path(CodePath::from_dirs(dirs));
    vm.preload_boot_support_modules()
        .expect("preload boot support modules");
    vm.load_file(ebin.join("concurrent_host_load_grain.beam"))
        .expect("load grain");
    let _host = GrainHost::get_or_init_for_atoms(vm.atoms());

    assert_eval_ok(&mut vm, "concurrent_host_load_grain", "run");
}

// ============================================================================
// Turn commits when storage fails, is fenced or crashes
// ============================================================================

/// A counter that adds 100 for a reminder. Each test registers it with its own options.
const COMMIT_PROBE_ERL: &str = r#"
-module(commit_probe).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_cast/2, handle_reminder/2, merge/3, upcast/2, upcast_entry/2]).
-export([compacting/0, journal/0, call_chain/0, snapshot/0, none/0, available/0, cents/0]).
-export([add/0, get/0, persist/0, noreply/0, unencodable/0, bad_options/0, rewrite/0]).
-export([total/1, add_forever/0, persist_once/0, draw_inside/0, reregister/0, cents3/0]).
-export([hold_inside/0, nest/0, cancel_once/0, schedule_once/0, between_pages/0]).
-export([start_persist/0, mail_while_persisting/0, persisted/0, kill_while_persisting/0]).
-export([deep/1, persist_deep/0, persist_often/0, persist_often/2, refused_deep/0, nested_deep/0]).
-export([start_add/0, kill_while_storing/0, no_late_answer/0, sandboxed/0]).

activate(_Id, fresh) -> {ok, 0};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_cast({add, N}, S) -> {noreply, S + N}.

handle_call({add, N}, _From, S) -> {reply, S + N, S + N};
handle_call(get, _From, S) -> {reply, S};
handle_call({persist, New}, _From, _S) ->
    Result = dreamvm_grain:persist(New),
    {reply, {Result, dreamvm_grain:state()}};
%% The nested turn's effect runs while this turn's effect waits for it.
handle_call(draw_inside, _From, _S) ->
    Drawn = dreamvm_grain:effect(ask, fun() -> dreamvm_grain:call({commit_probe, <<"k">>}, draw) end),
    {reply, Drawn};
%% As draw_inside, but this turn's effect never finishes.
handle_call(hold_inside, _From, _S) ->
    dreamvm_grain:effect(hold, fun() ->
        _ = dreamvm_grain:call({commit_probe, <<"k">>}, draw),
        receive never -> ok end
    end);
handle_call(nest, _From, S) ->
    Nested = dreamvm_grain:effect(nest, fun() ->
        [
            dreamvm_grain:persist(S + 1),
            dreamvm_grain:schedule_reminder(<<"no">>, {one_shot, 1 bsl 60}, tick),
            dreamvm_grain:cancel_reminder(1)
        ]
    end),
    {reply, Nested};
handle_call(cancel, _From, S) ->
    case dreamvm_grain:cancel_reminder(1) of
        {ok, true} -> {reply, S + 1, S + 1};
        {ok, false} -> {reply, S, S}
    end;
handle_call(schedule, _From, S) ->
    {ok, _} = dreamvm_grain:schedule_reminder(<<"later">>, {one_shot, 1 bsl 60}, tick),
    {reply, S + 1, S + 1};
handle_call(draw, _From, _S) ->
    Drawn = dreamvm_grain:effect(draw, fun() -> erlang:unique_integer([positive]) + 1000 end),
    {reply, Drawn, Drawn};
%% Reports the mail that arrived during the storage call, still in its order.
handle_call({persist_for, Driver}, _From, S) ->
    Driver ! {persisting, self()},
    ok = dreamvm_grain:persist(S + 1),
    Mail = element(2, process_info(self(), messages)),
    lists:foreach(fun(M) -> receive M -> ok end end, Mail),
    {reply, Mail};
handle_call(self, _From, _S) -> {reply, self()};
%% What each kind of call does where native calls are nested as deep as they go.
handle_call({deep, What}, _From, S) -> {reply, deep(What), S + 1};
%% Commits although its storage call raised.
handle_call(persist_deep, _From, S) ->
    refused = deep({persist, S + 1}),
    drawn = dreamvm_grain:effect(after_it, fun() -> drawn end),
    {reply, S + 1, S + 1};
handle_call({persist_often, N}, _From, S) ->
    {reply, persist_often(N, S)};
handle_call(noreply, _From, _S) -> noreply;
handle_call({noreply, N}, _From, S) -> {noreply, S + N};
%% The nested turn changes the state this one was given.
handle_call(noreply_conflict, _From, S) ->
    _ = dreamvm_grain:call({commit_probe, <<"k">>}, {add, 1}),
    {noreply, S + 1000};
handle_call(unencodable, _From, S) -> {reply, fun() -> S end, S + 1000}.

handle_reminder(_Reminder, S) -> {ok, S + 100}.
merge(Main, Branch, _Meta) -> {ok, Main + Branch}.

upcast(1, bad) -> {error, bad_state};
%% Registers the next schema while a rewrite to schema 2 is converting this state.
upcast(1, reregister) ->
    case erlang:put(reregistered, true) of
        undefined -> ok = cents3();
        true -> ok
    end,
    {ok, 7};
upcast(2, S) -> {ok, S * 10};
upcast(1, S) -> {ok, S * 100}.
upcast_entry(1, {add, N}) -> {ok, {add, N * 100}}.

register(Options) -> dreamvm_grain:register_type(commit_probe, Options).
compacting() -> register(#{durability => journal, max_journal_entries_before_snapshot => 1}).
journal() -> register(#{durability => journal}).
call_chain() -> register(#{durability => journal, reentrancy => call_chain}).
snapshot() -> register(#{durability => snapshot}).
none() -> register(#{durability => none}).
available() -> register(#{durability => journal, partition => availability}).
cents() -> register(#{durability => journal, schema => 2}).
cents3() -> register(#{durability => journal, schema => 3}).

ask(Request) -> dreamvm_grain:call({commit_probe, <<"k">>}, Request, 10000).
once(Request) ->
    dreamvm_grain:call({commit_probe, <<"k">>}, Request, #{request_id => 7, timeout => 10000}).

add() -> once({add, 5}).
get() -> ask(get).
add_forever() -> dreamvm_grain:call({commit_probe, <<"k">>}, {add, 5}, infinity).
persist() -> ask({persist, 50}).
persist_once() -> {ok, 50} = once({persist, 50}), ok.
draw_inside() -> ask(draw_inside).
hold_inside() -> spawn(fun() -> ask(hold_inside) end), ok.
nest() ->
    [{error, nested_in_effect}, {error, nested_in_effect}, {error, nested_in_effect}] = ask(nest),
    ok.
cancel_once() -> once(cancel).
schedule_once() -> once(schedule).
unencodable() -> ask(unencodable).

start_persist() ->
    Self = self(),
    spawn(fun() ->
        Driver = self(),
        Asker = spawn(fun() -> Driver ! {answer, ask({persist_for, Driver})} end),
        Grain = receive {persisting, G} -> G end,
        persistent_term:put({?MODULE, persisting}, {Grain, Driver}),
        Self ! started,
        Answer = receive {answer, A} -> A end,
        receive {answer_to, To} -> To ! {Asker, Answer} end
    end),
    receive started -> ok end.

mail_while_persisting() ->
    {Grain, _} = persistent_term:get({?MODULE, persisting}),
    [Grain ! M || M <- [one, two]],
    %% Nothing but this mail is in the mailbox, and none of it ends the wait.
    {messages, [one, two]} = process_info(Grain, messages),
    {status, waiting} = process_info(Grain, status),
    ok.

persisted() ->
    {_, Driver} = persistent_term:get({?MODULE, persisting}),
    Driver ! {answer_to, self()},
    receive {_Asker, [one, two]} -> ok end.

%% The store still holds the write when the grain dies and its caller hears of it.
kill_while_persisting() ->
    {Grain, Driver} = persistent_term:get({?MODULE, persisting}),
    Ref = monitor(process, Grain),
    exit(Grain, kill),
    receive {'DOWN', Ref, process, Grain, killed} -> ok end,
    Driver ! {answer_to, self()},
    receive {_Asker, {error, {handoff_failed, _}}} -> ok end.

%% Nests native calls up to the VM's limit, where a storage call cannot suspend either.
deep(What) ->
    try commit_probe_nest:hop(What)
    catch
        error:system_limit ->
            try at_limit(What) of
                Done -> Done
            catch
                error:system_limit:Stack -> refused(Stack)
            end
    end.

at_limit({persist, New}) -> dreamvm_grain:persist(New);
at_limit(effect) -> dreamvm_grain:effect(side, fun() -> side_effect(), done end);
at_limit(call) -> dreamvm_grain:call({commit_probe, <<"other">>}, {add, 1}, 10000);
at_limit(cast) -> dreamvm_grain:cast({commit_probe, <<"other">>}, {add, 1});
at_limit(cold_cast) -> dreamvm_grain:cast({commit_probe, <<"cold">>}, {add, 1});
at_limit(own) -> element(1, ask({add, 1})).

side_effect() -> persistent_term:put({?MODULE, side_effect}, true).

%% The exception gives neither this process nor another anything that starts the refused call.
refused([{_, Function, Args, _} | _] = Stack) ->
    true = Function =/= '__await_io__',
    Await = fun(Id) ->
        try '__dreamvm_host':'__await_io__'(Id) of Started -> {started, Started}
        catch error:_ -> refused
        end
    end,
    Given = [Stack, {some, 1}] ++ [A || Args =/= [], is_list(Args), A <- Args],
    Self = self(),
    {Other, Ref} = spawn_monitor(fun() -> Self ! {self(), [Await(G) || G <- Given]} end),
    receive {'DOWN', Ref, process, Other, normal} -> ok end,
    Tried = receive {Other, T} -> T end,
    [] = [X || X <- Tried ++ [Await(G) || G <- Given], X =/= refused],
    refused.

%% An effect whose result could not be journaled does not happen.
refused_deep() ->
    0 = total(<<"other">>),
    lists:foreach(
        fun(What) ->
            {error, {handoff_failed, <<"the VM refused a storage call", _/binary>>}} =
                ask({deep, What})
        end,
        [effect, call, cast, cold_cast]
    ),
    false = persistent_term:get({?MODULE, side_effect}, false),
    [0, 0] = [total(Id) || Id <- [<<"other">>, <<"cold">>]],
    ok.

%% Neither does a nested turn that could not be stored, while the turn around it commits.
nested_deep() ->
    error = ask({deep, own}),
    1 = ask(get),
    ok.

start_add() ->
    Grain = ask(self),
    Asker = spawn(fun() ->
        Answer = add_forever(),
        receive {answer_to, To} -> To ! {self(), Answer} end,
        receive {mail_to, Late} -> Late ! {self(), process_info(self(), messages)} end
    end),
    persistent_term:put({?MODULE, adding}, {Grain, Asker}),
    ok.

kill_while_storing() ->
    {Grain, Asker} = persistent_term:get({?MODULE, adding}),
    Ref = monitor(process, Grain),
    exit(Grain, kill),
    receive {'DOWN', Ref, process, Grain, killed} -> ok end,
    Asker ! {answer_to, self()},
    receive
        {Asker, {error, {handoff_failed, <<"the BEAM grain activation stopped", _/binary>>}}} -> ok
    end.

no_late_answer() ->
    {_, Asker} = persistent_term:get({?MODULE, adding}),
    Asker ! {mail_to, self()},
    receive {Asker, {messages, []}} -> ok end.

sandboxed() ->
    undef = try commit_probe_nest:hop(persist) catch error:Denied -> Denied end,
    false = erlang:function_exported(commit_probe_nest, hop, 1),
    5 = ask({add, 5}),
    {ok, 50} = ask({persist, 50}),
    ok.

persist_often() -> ask({persist_often, 5000}).
persist_often(0, S) -> S;
persist_often(N, S) ->
    ok = dreamvm_grain:persist(S + 1),
    persist_often(N - 1, dreamvm_grain:state()).

persist_deep() ->
    {error, {handoff_failed, <<"the VM refused a storage call", _/binary>>}} = ask(persist_deep),
    ok.
rewrite() -> dreamvm_grain:rewrite(commit_probe).
total(Id) -> dreamvm_grain:call({commit_probe, Id}, get, 10000).

%% Registers the next schema between the first page of a rewrite to schema 2 and its second.
between_pages() ->
    Page = fun(Cursor) -> '__dreamvm_host':'__bif_rewrite_page__'(commit_probe, Cursor) end,
    {batch, commit_probe, 2, Items, Next} = Page(0),
    64 = length(Items),
    ok = cents3(),
    {error, {handoff_failed, <<"the grain type was registered again", _/binary>>}} = Page(Next),
    [
        skipped = '__dreamvm_host':'__bif_rewrite_commit_item__'(Held, discard, [])
     || {Held, _, _} <- Items
    ],
    {ok, 65} = rewrite(),
    ok.

reregister() ->
    {error, _} = rewrite(),
    {ok, 1} = rewrite(),
    70 = total(<<"moved">>),
    ok.

noreply() ->
    ok = ask(noreply),
    ok = once({noreply, 5}),
    ok = once({noreply, 5}),
    5 = ask(get),
    {error, {reentrant_state_conflict, _, _}} = ask(noreply_conflict),
    6 = ask(get),
    ok.

bad_options() ->
    lists:foreach(
        fun(Bad) ->
            badarg = try register(maps:merge(#{durability => none}, Bad)) catch error:E -> E end
        end,
        [
            #{Key => Value}
         || Key <- [max_concurrent_activations, schema, dedup_capacity],
            Value <- [0, -1, 1 bsl 32, (1 bsl 64) + 1, one]
        ] ++ [#{max_journal_entries_before_snapshot => 1 bsl 32}]
    ),
    ok.
"#;

type MemStore = grain_support::HookedStore<InMemoryGrainStore>;

/// The [`COMMIT_PROBE_ERL`] grains of one test, whose VM can be started again on its store.
struct CommitProbe {
    _tmp: tempfile::TempDir,
    ebin: PathBuf,
    store: Arc<MemStore>,
    options: &'static str,
}

impl CommitProbe {
    fn compile(options: &'static str) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ebin = compile_erl_batch(tmp.path(), &[("commit_probe", COMMIT_PROBE_ERL)]);
        Self {
            _tmp: tmp,
            ebin,
            store: grain_support::HookedStore::new(InMemoryGrainStore::new()),
            options,
        }
    }

    fn key() -> GrainKey {
        GrainKey::from_static("commit_probe", "k")
    }

    fn start(&self) -> (VmIsolate, Arc<GrainHost>) {
        self.store.unhook();
        let mut vm = new_core_vm_with_ebin(&self.ebin, None);
        let host = GrainHost::get_or_init_for_atoms(vm.atoms());
        host.set_default_store(self.store.clone());
        assert_eval_ok(&mut vm, "commit_probe", self.options);
        (vm, host)
    }

    /// Store a reminder due at 10, as an earlier activation would have.
    fn seed_reminder(&self) {
        let mut reminder = grain_support::one_shot(1, 10);
        reminder.payload = etf(&Atom::known("tick"));
        grain_support::seed_reminder(self.store.as_ref(), &Self::key(), &reminder);
    }

    /// Reports each acknowledgement `at` the given point, failing it when `fails`.
    fn watch_acks(&self, at: grain_support::At, fails: bool) -> std::sync::mpsc::Receiver<()> {
        let (seen_tx, seen) = std::sync::mpsc::channel();
        self.store.hook(move |call| {
            if call.is(at, dreamvm_core_actor::grain::FaultOp::AckReminder) {
                let _ = seen_tx.send(());
                if fails {
                    return Err(grain_support::crashed());
                }
            }
            Ok(())
        });
        seen
    }

    /// Fence the next reminder acknowledgement.
    fn fence_next_ack(&self) {
        let fenced = std::sync::atomic::AtomicBool::new(false);
        self.store.hook(move |call| {
            let ack = call.is(
                grain_support::At::Before,
                dreamvm_core_actor::grain::FaultOp::AckReminder,
            );
            if ack && !fenced.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Err(grain_support::stale_epoch());
            }
            Ok(())
        });
    }

    fn reminders(&self) -> usize {
        grain_support::stored_reminders(self.store.as_ref()).len()
    }
}

const HANG: Duration = Duration::from_secs(10);

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed() < HANG, "still waiting: {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn probe(vm: &mut VmIsolate, func: &str) -> ExecOutcome {
    vm.run_scheduled_etf("commit_probe", func, &[])
        .unwrap_or_else(|e| panic!("commit_probe:{func}/0 VM error: {e}"))
}

/// A snapshot that prunes a turn's journal records carries the turn's receipt, so a crash
/// right after it neither loses the reply nor repeats the turn.
#[test]
fn beam_receipts_survive_a_crash_after_the_compaction_snapshot() {
    use dreamvm_core_actor::grain::GrainStorageAdapter;
    use grain_support::At;

    let probe_grain = CommitProbe::compile("compacting");
    probe_grain.seed_reminder();
    {
        let (mut vm, _host) = probe_grain.start();
        grain_support::crash_after_snapshot(&probe_grain.store);
        assert_eq!(eval_int(&mut vm, "commit_probe", "add"), 5);
    }
    {
        let (mut vm, host) = probe_grain.start();
        assert_eq!(eval_int(&mut vm, "commit_probe", "add"), 5, "cached reply");
        let acking = probe_grain.watch_acks(At::Before, true);
        assert_eq!(host.tick_due_reminders(10), 1);
        acking.recv_timeout(HANG).expect("the turn committed");
        let loaded = probe_grain
            .store
            .inner
            .fence_bump_and_load(&CommitProbe::key(), 1)
            .expect("load");
        assert!(loaded.journal.is_empty(), "the snapshot pruned the journal");
    }
    let (mut vm, host) = probe_grain.start();
    let acked = probe_grain.watch_acks(At::After, false);
    assert_eq!(host.tick_due_reminders(10), 1, "delivered again");
    acked.recv_timeout(HANG).expect("acknowledged");
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 105, "ran once");
    assert_eq!(probe_grain.reminders(), 0);
}

/// An activation fenced while it compacts stops; its committed turn is replayed from the
/// journal, and a retry of the call gets the journaled reply.
#[test]
fn beam_fenced_compaction_stops_the_activation_and_keeps_the_turn() {
    let probe_grain = CommitProbe::compile("compacting");
    let (mut vm, host) = probe_grain.start();
    grain_support::fence_next_snapshot(&probe_grain.store);
    assert_error(probe(&mut vm, "add"));
    assert_eq!(host.info().stale_epoch_kills, 1);
    assert_eq!(eval_int(&mut vm, "commit_probe", "add"), 5);
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 5);
}

/// When neither the reply nor the record replacing it can be written, the activation stops
/// without caching either, and the next one resumes the turn.
#[test]
fn beam_failed_oversized_fallback_stops_the_activation() {
    let probe_grain = CommitProbe::compile("journal");
    let (mut vm, _host) = probe_grain.start();
    grain_support::fail_oversized_fallback(&probe_grain.store);
    assert_error(probe(&mut vm, "add"));
    probe_grain.store.unhook();
    assert_eq!(eval_int(&mut vm, "commit_probe", "add"), 5);
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 5);
}

/// A call whose callback gives no reply answers `ok`, with the same state checks as a reply.
#[test]
fn beam_noreply_call_answers_ok() {
    let (mut vm, _host) = CommitProbe::compile("call_chain").start();
    assert_eval_ok(&mut vm, "commit_probe", "noreply");
}

/// A reply that cannot be encoded fails its call and drops the turn's state.
#[test]
fn beam_unencodable_reply_fails_its_call() {
    let (mut vm, _host) = CommitProbe::compile("journal").start();
    assert_eq!(eval_int(&mut vm, "commit_probe", "add"), 5);
    assert_error(probe(&mut vm, "unencodable"));
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 5);
}

/// `persist/1` changes the state only once it is stored.
#[test]
fn beam_failed_persist_leaves_the_state_alone() {
    use dreamvm_core_actor::grain::{FaultOp, StorageError};

    let probe_grain = CommitProbe::compile("snapshot");
    let (mut vm, _host) = probe_grain.start();
    assert_eq!(eval_int(&mut vm, "commit_probe", "add"), 5);
    probe_grain.store.hook(|call| match call.op {
        FaultOp::PutSnapshot => Err(StorageError::Io("disk full".into())),
        _ => Ok(()),
    });
    let persisted = |outcome| match outcome {
        ExecOutcome::Value(Term::Tuple(ref items)) if items.len() == 2 => {
            let ok = matches!(&items[0], Term::Atom(a) if a.as_str() == "ok");
            (ok, term_int(&items[1]))
        }
        other => panic!("expected {{Result, State}}, got {other:?}"),
    };
    assert_eq!(persisted(probe(&mut vm, "persist")), (false, Some(5)));
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 5);
    probe_grain.store.unhook();
    assert_eq!(persisted(probe(&mut vm, "persist")), (true, Some(50)));
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 50);
}

/// Replaying a turn that persisted a state restores that state.
#[test]
fn beam_replayed_persist_restores_its_state() {
    use dreamvm_core_actor::grain::{FaultOp, StorageError};

    let probe_grain = CommitProbe::compile("journal");
    {
        let (mut vm, _host) = probe_grain.start();
        // Without its snapshot, the turn is left to replay.
        probe_grain.store.hook(|call| match call.op {
            FaultOp::PutSnapshot => Err(StorageError::Io("disk full".into())),
            _ => Ok(()),
        });
        probe(&mut vm, "persist");
        assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 50);
    }
    let (mut vm, _host) = probe_grain.start();
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 50);
}

/// Counts that do not fit are refused instead of being truncated.
#[test]
fn beam_register_type_rejects_counts_out_of_range() {
    let (mut vm, _host) = CommitProbe::compile("none").start();
    assert_eval_ok(&mut vm, "commit_probe", "bad_options");
}

/// A reminder due while the node is in the minority changes no branch, and runs on the main
/// copy once the node is back in the majority.
#[test]
fn beam_minority_reminder_waits_for_the_majority() {
    let probe_grain = CommitProbe::compile("available");
    probe_grain.seed_reminder();
    let (mut vm, host) = probe_grain.start();
    host.quorum().set_voters(3, 2);
    assert_eq!(eval_int(&mut vm, "commit_probe", "add"), 5);
    host.quorum().set_voters(3, 1);
    // The grain is running, so each call queues behind the reminder sent before it.
    host.tick_due_reminders(10);
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 0, "empty branch");
    assert_eq!(probe_grain.reminders(), 1);
    host.quorum().set_voters(3, 2);
    let acked = probe_grain.watch_acks(grain_support::At::After, false);
    assert_eq!(host.tick_due_reminders(11), 1, "armed again");
    acked.recv_timeout(HANG).expect("acknowledged");
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 105);
    assert_eq!(probe_grain.reminders(), 0);
}

/// A reminder is acknowledged once its turn finishes, whatever the grain stores.
#[test]
fn beam_reminders_of_grains_without_a_journal_are_acknowledged() {
    for options in ["snapshot", "none"] {
        let probe_grain = CommitProbe::compile(options);
        probe_grain.seed_reminder();
        let (mut vm, host) = probe_grain.start();
        let acked = probe_grain.watch_acks(grain_support::At::After, false);
        assert_eq!(host.tick_due_reminders(10), 1, "{options}");
        acked.recv_timeout(HANG).expect("acknowledged");
        assert_eq!(probe_grain.reminders(), 0, "{options}");
        assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 100, "{options}");
    }
}

/// `rewrite/1` converts stored grains of an older schema, journal-only ones included, does
/// not fence a grain that needs no conversion, and reports one it cannot convert. The grains
/// of a failed batch stay usable.
#[test]
fn beam_rewrite_fences_only_the_grains_it_converts() {
    use dreamvm_core_actor::grain::{GrainStorageAdapter, JournalRecord, JournalTurnKind};

    let probe_grain = CommitProbe::compile("cents");
    let store = &probe_grain.store.inner;
    let put = |id: &'static str, schema, bytes| {
        let key = GrainKey::from_static("commit_probe", id);
        let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
        let snapshot = SnapshotRecord {
            epoch,
            last_turn_seq: 1,
            schema,
            payload_kind: SnapshotPayloadKind::PortableEtf,
            bytes,
            dedup_entries: Vec::new(),
        };
        store
            .put_snapshot(&key, epoch, &snapshot, 1)
            .expect("snapshot");
    };
    let epoch = |id| store.current_epoch(&GrainKey::from_static("commit_probe", id));
    let total = |vm: &mut VmIsolate, id: &str| {
        let id = Term::Binary(id.as_bytes().to_vec());
        match vm.run_scheduled_etf("commit_probe", "total", &[id]) {
            Ok(ExecOutcome::Value(ref term)) => term_int(term),
            other => panic!("total/1 returned {other:?}"),
        }
    };
    put("current", 2, etf(&700_i64));
    let key = GrainKey::from_static("commit_probe", "journal");
    let fenced = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
    let turn = [
        JournalRecord::TurnStart {
            turn_seq: 1,
            schema: 1,
            request_id: None,
            kind: JournalTurnKind::Call,
            payload: etf(&(Atom::known("add"), 3_i64)),
        },
        JournalRecord::TurnCommit {
            turn_seq: 1,
            reply_bytes: etf(&3_i64),
        },
    ];
    store.append_journal(&key, fenced, &turn).expect("journal");

    let (mut vm, _host) = probe_grain.start();
    let before = (epoch("current"), epoch("journal"));
    assert_tuple(
        probe(&mut vm, "rewrite"),
        &[Term::Atom(Atom::known("ok")), Term::SmallInteger(1)],
    );
    assert_eq!(epoch("current"), before.0);
    assert!(epoch("journal") > before.1);
    assert_eq!(total(&mut vm, "current"), Some(700));
    assert_eq!(total(&mut vm, "journal"), Some(300));

    put("bad", 1, etf(&Atom::known("bad")));
    put("good", 1, etf(&2_i64));
    assert_error(probe(&mut vm, "rewrite"));
    assert_eq!(total(&mut vm, "good"), Some(200));

    put("newer", 3, etf(&1_i64));
    put("bad", 2, etf(&1_i64));
    let newer = epoch("newer");
    assert_error(probe(&mut vm, "rewrite"));
    assert_eq!(epoch("newer"), newer);
}

/// A rewrite does not commit what it converted for a registration that has been replaced.
#[test]
fn beam_rewrite_stops_when_its_type_is_registered_again() {
    use dreamvm_core_actor::grain::GrainStorageAdapter;

    let probe_grain = CommitProbe::compile("cents");
    let store = &probe_grain.store.inner;
    let key = GrainKey::from_static("commit_probe", "moved");
    let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
    let snapshot = SnapshotRecord {
        epoch,
        last_turn_seq: 1,
        schema: 1,
        payload_kind: SnapshotPayloadKind::PortableEtf,
        bytes: etf(&Atom::known("reregister")),
        dedup_entries: Vec::new(),
    };
    store
        .put_snapshot(&key, epoch, &snapshot, 1)
        .expect("snapshot");
    let (mut vm, _host) = probe_grain.start();
    let written = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    probe_grain.store.hook({
        let written = Arc::clone(&written);
        move |call| {
            if call.op == dreamvm_core_actor::grain::FaultOp::ReplaceSnapshotAndJournal
                && call.at == grain_support::At::After
            {
                written.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(())
        }
    });
    assert_eval_ok(&mut vm, "commit_probe", "reregister");
    assert_eq!(written.load(std::sync::atomic::Ordering::SeqCst), 1);
    let stored = store.fence_bump_and_load(&key, 1).expect("load").snapshot;
    assert_eq!(stored.expect("snapshot").schema, 3);
}

/// A rewrite whose type is registered again between two of its pages stops, and the next
/// one converts every page.
#[test]
fn beam_rewrite_stops_when_its_type_is_registered_again_between_pages() {
    use dreamvm_core_actor::grain::GrainStorageAdapter;

    let probe_grain = CommitProbe::compile("cents");
    let (mut vm, host) = probe_grain.start();
    // Its pages are returned at once, so the probe can fetch them itself.
    let store = Arc::new(InMemoryGrainStore::new());
    host.set_default_store(store.clone());
    for id in 0..65 {
        let key = GrainKey::from_static("commit_probe", format!("k{id}"));
        let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
        let snapshot = SnapshotRecord {
            epoch,
            last_turn_seq: 1,
            schema: 1,
            payload_kind: SnapshotPayloadKind::PortableEtf,
            bytes: etf(&7_i64),
            dedup_entries: Vec::new(),
        };
        store
            .put_snapshot(&key, epoch, &snapshot, 1)
            .expect("snapshot");
    }
    assert_eval_ok(&mut vm, "commit_probe", "cents");
    assert_eval_ok(&mut vm, "commit_probe", "between_pages");
}

/// `effect/2` of a journaled grain can neither persist nor change reminders, as in Rust.
#[test]
fn beam_journaled_effect_refuses_persist_and_reminders() {
    for options in ["journal", "call_chain"] {
        let probe_grain = CommitProbe::compile(options);
        let (mut vm, _host) = probe_grain.start();
        assert_eval_ok(&mut vm, "commit_probe", "nest");
        assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 0);
        assert_eq!(probe_grain.reminders(), 0);
    }
}

/// A journaled turn interrupted right after its cancellation was stored resumes with the
/// result its first run got, or would have got.
#[test]
fn beam_journaled_cancel_resumes_with_its_result() {
    use dreamvm_core_actor::grain::{FaultOp, StorageError};

    for crash in [true, false] {
        let probe_grain = CommitProbe::compile("journal");
        probe_grain.seed_reminder();
        let (mut vm, host) = probe_grain.start();
        if crash {
            grain_support::crash_after(&probe_grain.store, FaultOp::AckReminder);
        } else {
            probe_grain.store.hook(|call| {
                match call.is(grain_support::At::After, FaultOp::AckReminder) {
                    true => Err(StorageError::Io("the answer was lost".into())),
                    false => Ok(()),
                }
            });
        }
        assert_error(probe(&mut vm, "cancel_once"));
        assert_eq!(probe_grain.reminders(), 0);
        probe_grain.store.unhook();
        let resumed = eval_int(&mut vm, "commit_probe", "cancel_once");
        assert_eq!(resumed, 1, "crash: {crash}");
        assert_eq!(host.tick_due_reminders(10), 0, "its timer is gone");
    }
}

/// A turn that failed to commit is retried from the start and replaces its reminder.
#[test]
fn beam_retried_turn_schedules_the_same_reminder() {
    use dreamvm_core_actor::grain::{FaultOp, JournalRecord};

    for options in ["journal", "call_chain"] {
        let probe_grain = CommitProbe::compile(options);
        let (mut vm, _host) = probe_grain.start();
        probe_grain.store.hook(|call| {
            let commits = matches!(call.records.last(), Some(JournalRecord::TurnCommit { .. }));
            match call.is(grain_support::At::Before, FaultOp::AppendJournal) && commits {
                true => Err(grain_support::crashed()),
                false => Ok(()),
            }
        });
        assert_error(probe(&mut vm, "schedule_once"));
        let stored = grain_support::stored_reminders(probe_grain.store.as_ref());
        assert_eq!(stored.len(), 1);
        probe_grain.store.unhook();
        assert_eq!(eval_int(&mut vm, "commit_probe", "schedule_once"), 1);
        let retried = grain_support::stored_reminders(probe_grain.store.as_ref());
        assert_eq!(retried, stored, "{options}");
    }
}

/// A turn nested in another turn's `effect/2` is recovered with its own effect when the node
/// stops while the outer effect still waits.
#[test]
fn beam_turn_nested_in_an_unfinished_effect_is_recovered() {
    use dreamvm_core_actor::grain::{FaultOp, GrainStorageAdapter, JournalRecord};

    let probe_grain = CommitProbe::compile("call_chain");
    {
        let (mut vm, _host) = probe_grain.start();
        let (committed_tx, committed) = std::sync::mpsc::channel();
        probe_grain.store.hook(move |call| {
            if call.is(grain_support::At::After, FaultOp::AppendJournal)
                && matches!(call.records.last(), Some(JournalRecord::TurnCommit { .. }))
            {
                let _ = committed_tx.send(());
            }
            Ok(())
        });
        assert_eval_ok(&mut vm, "commit_probe", "hold_inside");
        committed
            .recv_timeout(HANG)
            .expect("the inner turn commits");
        // The node stops here: nothing it does on its way down is stored.
        probe_grain.store.hook(|_| Err(grain_support::crashed()));
    }
    let journal = probe_grain
        .store
        .inner
        .fence_bump_and_load(&CommitProbe::key(), 1)
        .expect("load")
        .journal;
    let [
        JournalRecord::TurnStart { .. },
        JournalRecord::EffectCompletion { result_bytes, .. },
        JournalRecord::TurnCommit { reply_bytes, .. },
    ] = journal.as_slice()
    else {
        panic!("only the inner turn is stored: {journal:?}");
    };
    assert_eq!(result_bytes, reply_bytes, "it replied with its effect");
    let (mut vm, _host) = probe_grain.start();
    let recovered = eval_int(&mut vm, "commit_probe", "get");
    assert!(recovered > 1000, "{recovered}");
    assert_eq!(&etf(&recovered), result_bytes);
}

/// A turn nested in another turn's `effect/2` journals its own effects, so replay returns
/// the value it drew instead of drawing again.
#[test]
fn beam_turn_nested_in_an_effect_replays_its_own_effects() {
    use dreamvm_core_actor::grain::{FaultOp, GrainStorageAdapter, JournalRecord, StorageError};

    let probe_grain = CommitProbe::compile("call_chain");
    let drawn = {
        let (mut vm, _host) = probe_grain.start();
        // Without a snapshot, both turns are left to replay.
        probe_grain.store.hook(|call| match call.op {
            FaultOp::PutSnapshot => Err(StorageError::Io("disk full".into())),
            _ => Ok(()),
        });
        let drawn = eval_int(&mut vm, "commit_probe", "draw_inside");
        assert_eq!(eval_int(&mut vm, "commit_probe", "get"), drawn);
        drawn
    };
    let loaded = probe_grain
        .store
        .inner
        .fence_bump_and_load(&CommitProbe::key(), 1)
        .expect("load");
    let effects = loaded
        .journal
        .iter()
        .filter(|record| matches!(record, JournalRecord::EffectCompletion { .. }));
    assert_eq!(effects.count(), 2, "{:?}", loaded.journal);
    let (mut vm, _host) = probe_grain.start();
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), drawn);
}

/// A store that panics while a turn starts or commits fails the turn's caller, even one that
/// waits forever without a request ID, and the grain starts again.
#[test]
fn beam_panicking_store_answers_the_caller() {
    use dreamvm_core_actor::grain::{FaultOp, JournalRecord};
    use std::sync::atomic::{AtomicBool, Ordering};

    let starts: fn(&JournalRecord) -> bool = |r| matches!(r, JournalRecord::TurnStart { .. });
    let commits: fn(&JournalRecord) -> bool = |r| matches!(r, JournalRecord::TurnCommit { .. });
    // A turn that had started resumes on the next activation.
    for (panics_at, left) in [(starts, 0), (commits, 5)] {
        let probe_grain = CommitProbe::compile("journal");
        let (mut vm, _host) = probe_grain.start();
        let panicked = AtomicBool::new(false);
        probe_grain.store.hook(move |call| {
            let reached = call.is(grain_support::At::Before, FaultOp::AppendJournal)
                && call.records.iter().any(panics_at);
            assert!(
                !reached || panicked.swap(true, Ordering::SeqCst),
                "the store fails"
            );
            Ok(())
        });
        assert_error(probe(&mut vm, "add_forever"));
        assert_eq!(eval_int(&mut vm, "commit_probe", "get"), left);
    }
}

/// Holds each snapshot write: reports that it began, then waits for the returned sender to
/// release it or be dropped.
fn hold_snapshots(
    store: &MemStore,
) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    use dreamvm_core_actor::grain::FaultOp;

    let (began_tx, began) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    store.hook(move |call| {
        if call.is(grain_support::At::Before, FaultOp::PutSnapshot) {
            let _ = began_tx.send(());
            let _ = released.lock().expect("unpoisoned").recv();
        }
        Ok(())
    });
    (began, release)
}

/// A grain waiting for storage is suspended in the VM: its answer passes by the mailbox, and
/// mail that arrives meanwhile neither ends the wait nor is lost.
#[test]
fn beam_storage_wait_leaves_the_mailbox_alone() {
    let probe_grain = CommitProbe::compile("snapshot");
    let (mut vm, _host) = probe_grain.start();
    let (began, release) = hold_snapshots(&probe_grain.store);
    assert_eval_ok(&mut vm, "commit_probe", "start_persist");
    began.recv_timeout(HANG).expect("the write began");
    assert_eval_ok(&mut vm, "commit_probe", "mail_while_persisting");
    drop(release);
    assert_eval_ok(&mut vm, "commit_probe", "persisted");
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 1);
}

/// A grain killed while it waits for storage exits at once, and its caller hears of it while
/// the store still holds the write. The answer that comes later finds nobody, and the grain
/// starts again.
#[test]
fn beam_grain_killed_during_a_storage_wait_exits_at_once() {
    let probe_grain = CommitProbe::compile("snapshot");
    let (mut vm, _host) = probe_grain.start();
    let (began, release) = hold_snapshots(&probe_grain.store);
    assert_eval_ok(&mut vm, "commit_probe", "start_persist");
    began.recv_timeout(HANG).expect("the write began");
    assert_eval_ok(&mut vm, "commit_probe", "kill_while_persisting");
    drop(release);
    let restarted = eval_int(&mut vm, "commit_probe", "get");
    assert!(
        matches!(restarted, 0 | 1),
        "the write may have landed: {restarted}"
    );
}

/// A worker pool that takes no more jobs, as once its Tokio runtime has stopped, fails the
/// storage call instead of leaving the process suspended.
#[cfg(feature = "tokio")]
#[test]
fn beam_refused_storage_job_answers_the_caller() {
    let probe_grain = CommitProbe::compile("journal");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let (mut vm, _host) = {
        let _entered = runtime.enter();
        probe_grain.start()
    };
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 0);
    runtime.shutdown_background();
    assert_error(probe(&mut vm, "add_forever"));
}

#[cfg(feature = "jit")]
struct PoolJit(dreamvm_core_jit::SharedJitEngine);

#[cfg(feature = "jit")]
impl dreamvm_host_runtime::core_vm::CoreJitBackend for PoolJit {
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String> {
        self.0
            .run_sim_cluster_tiered_until_quiescent(cluster, reduction_budget, max_turns)
            .map_err(|e| e.to_string())
    }

    fn multi_pool_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        Some(self.0.custom_beam_factory(reduction_budget))
    }
}

/// Storage calls made from natively compiled code suspend and resume like interpreted ones:
/// each entry below returns from a wait to the compiled loop that makes the calls.
#[cfg(feature = "jit")]
#[test]
fn beam_storage_waits_resume_compiled_code() {
    let probe_grain = CommitProbe::compile("snapshot");
    let (mut vm, _host) = probe_grain.start();
    let engine = dreamvm_core_jit::SharedJitEngine::new(false).expect("JIT engine");
    vm.set_jit_backend(Some(Box::new(PoolJit(engine.clone()))));
    assert_eq!(eval_int(&mut vm, "commit_probe", "persist_often"), 5000);
    // The loop that makes the storage calls is what has to be compiled.
    let persist_often = || {
        let (code, atoms) = (vm.code_server(), vm.atoms());
        let probe = code.get_active(atoms.intern("commit_probe"));
        let probe = probe.expect("loaded");
        let entry = probe.find_export(atoms.intern("persist_often"), 2);
        let entry = entry.expect("exported");
        probe.native_entry_for_call(entry, 2).is_some()
    };
    wait_until("the calling function compiles", persist_often);
    let entered = engine.native_entry_count();
    assert_eq!(eval_int(&mut vm, "commit_probe", "persist_often"), 10_000);
    let resumed = engine.native_entry_count() - entered;
    assert!(resumed >= 5000, "entered compiled code {resumed} times");
}

#[dreamvm_bif_macro::bif(module = "commit_probe_nest", name = "hop")]
async fn commit_probe_hop(
    cx: &mut dreamvm_host_runtime::reentrant_bif::BifAsyncCtx<'_>,
    what: OwnedTerm,
) -> Result<Atom, dreamvm_host_runtime::reentrant_bif::BifCallError> {
    cx.apply("commit_probe", "deep", &[what]).await
}

/// Where native calls are nested as deep as the VM allows, a storage call raises and writes
/// nothing. A turn that catches the exception does not commit as if the call had worked.
#[test]
fn beam_turn_with_a_refused_storage_call_does_not_commit() {
    for options in ["snapshot", "journal"] {
        let probe_grain = CommitProbe::compile(options);
        let (mut vm, _host) = probe_grain.start();
        assert_eval_ok(&mut vm, "commit_probe", "persist_deep");
        assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 0, "{options}");
    }
}

/// At that depth an effect, a call or a cast whose result the turn could not journal is
/// refused before it happens.
#[test]
fn beam_unrecordable_effects_are_refused_before_they_run() {
    let (mut vm, _host) = CommitProbe::compile("journal").start();
    assert_eval_ok(&mut vm, "commit_probe", "refused_deep");
}

/// A reentrant turn that starts at that depth fails before its handler runs.
#[test]
fn beam_nested_turn_too_deep_to_store_does_not_run() {
    let (mut vm, _host) = CommitProbe::compile("call_chain").start();
    assert_eval_ok(&mut vm, "commit_probe", "nested_deep");
}

/// A grain killed while storage starts or commits its turn leaves no caller waiting for the
/// write, and the write that ends later answers nobody.
#[test]
fn beam_grain_killed_at_a_journal_write_answers_its_caller() {
    use dreamvm_core_actor::grain::FaultOp;

    for (boundary, nth) in [("begin", 0), ("commit", 1)] {
        let probe_grain = CommitProbe::compile("journal");
        let (mut vm, _host) = probe_grain.start();
        assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 0);
        let (began_tx, began) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let (ended_tx, ended) = std::sync::mpsc::channel();
        let released = std::sync::Mutex::new(released);
        let writes = std::sync::atomic::AtomicUsize::new(0);
        // `start_add` asks for the PID first, which is a journaled turn of two writes.
        probe_grain.store.hook(move |call| {
            if call.is(grain_support::At::Before, FaultOp::AppendJournal)
                && writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2 + nth
            {
                let _ = began_tx.send(());
                let _ = released.lock().expect("unpoisoned").recv();
                let _ = ended_tx.send(());
            }
            Ok(())
        });
        assert_eval_ok(&mut vm, "commit_probe", "start_add");
        began.recv_timeout(HANG).expect(boundary);
        assert_eval_ok(&mut vm, "commit_probe", "kill_while_storing");
        drop(release);
        ended.recv_timeout(HANG).expect(boundary);
        let restarted = eval_int(&mut vm, "commit_probe", "get");
        assert!(matches!(restarted, 0 | 5), "{boundary}: {restarted}");
        assert_eval_ok(&mut vm, "commit_probe", "no_late_answer");
    }
}

/// A sandbox that admits grains but no reentrant native functions still lets them wait for
/// storage.
#[test]
fn beam_grain_storage_works_where_reentrant_bifs_are_denied() {
    use dreamvm_core_bif::{SandboxPolicy, SandboxSurface};

    let (mut vm, _host) = CommitProbe::compile("journal").start();
    let policy =
        SandboxPolicy::for_surface(SandboxSurface::TrustedNode).with_allow_reentrant_bifs(false);
    vm.code_server().set_sandbox_policy(policy);
    assert_eval_ok(&mut vm, "commit_probe", "sandboxed");
}

/// A store that panics while a reminder's turn commits leaves the reminder to be delivered
/// again.
#[test]
fn beam_panicking_store_answers_the_reminder() {
    use dreamvm_core_actor::grain::{FaultOp, JournalRecord};
    use std::sync::atomic::{AtomicBool, Ordering};

    let probe_grain = CommitProbe::compile("journal");
    probe_grain.seed_reminder();
    let (mut vm, host) = probe_grain.start();
    let panicked = Arc::new(AtomicBool::new(false));
    probe_grain.store.hook({
        let panicked = Arc::clone(&panicked);
        move |call| {
            let commit = call.is(grain_support::At::Before, FaultOp::AppendJournal)
                && matches!(call.records.last(), Some(JournalRecord::TurnCommit { .. }));
            assert!(
                !commit || panicked.swap(true, Ordering::SeqCst),
                "the store fails"
            );
            Ok(())
        }
    });
    assert_eq!(host.tick_due_reminders(10), 1);
    wait_until("the commit fails", || panicked.load(Ordering::SeqCst));
    let mut now = 10;
    wait_until("the reminder is acknowledged", || {
        now += 1_000;
        host.tick_due_reminders(now);
        probe_grain.reminders() == 0
    });
    assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 100, "ran once");
}

/// A store that panics while it acknowledges a reminder stops the activation, both after the
/// reminder's turn and when an earlier activation already ran it. The acknowledgement is
/// written again, and the turn is not.
#[test]
fn beam_panicking_acknowledgement_stops_the_activation() {
    use dreamvm_core_actor::grain::{FaultOp, GrainStorageAdapter};
    use std::sync::atomic::{AtomicBool, Ordering};

    for already_ran in [false, true] {
        let probe_grain = CommitProbe::compile("journal");
        probe_grain.seed_reminder();
        if already_ran {
            let (_vm, host) = probe_grain.start();
            let acking = probe_grain.watch_acks(grain_support::At::Before, true);
            assert_eq!(host.tick_due_reminders(10), 1);
            acking.recv_timeout(HANG).expect("the turn committed");
        }
        let (mut vm, host) = probe_grain.start();
        let panicked = Arc::new(AtomicBool::new(false));
        probe_grain.store.hook({
            let panicked = Arc::clone(&panicked);
            move |call| {
                let acks = call.is(grain_support::At::Before, FaultOp::AckReminder);
                assert!(
                    !acks || panicked.swap(true, Ordering::SeqCst),
                    "the store fails"
                );
                Ok(())
            }
        });
        assert_eq!(host.tick_due_reminders(10), 1);
        wait_until("the acknowledgement fails", || {
            panicked.load(Ordering::SeqCst)
        });
        let mut now = 10;
        wait_until("the reminder is acknowledged", || {
            now += 1_000;
            host.tick_due_reminders(now);
            probe_grain.reminders() == 0
        });
        let fence = || probe_grain.store.current_epoch(&CommitProbe::key());
        let panicked_at = fence().expect("fence");
        assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 100, "ran once");
        assert!(fence().expect("fence") > panicked_at, "a new activation");
    }
}

/// Replaying a turn that asked for a snapshot with `persist/1` writes it after the last
/// replayed turn, with the receipt of a turn that only finished now. One fenced there stops.
#[test]
fn beam_replayed_persist_compacts_the_journal() {
    use dreamvm_core_actor::grain::{FaultOp, GrainStorageAdapter, JournalRecord, StorageError};

    for interrupted in [false, true] {
        let probe_grain = CommitProbe::compile("journal");
        {
            let (mut vm, _host) = probe_grain.start();
            probe_grain.store.hook(move |call| {
                let commit = matches!(call.records.last(), Some(JournalRecord::TurnCommit { .. }));
                if call.op == FaultOp::PutSnapshot || (interrupted && commit) {
                    return Err(StorageError::Io("disk full".into()));
                }
                Ok(())
            });
            if interrupted {
                assert!(
                    vm.run_scheduled_etf("commit_probe", "persist_once", &[])
                        .is_ok_and(|end| !matches!(end, ExecOutcome::Value(_)))
                );
            } else {
                assert_eval_ok(&mut vm, "commit_probe", "persist_once");
            }
        }
        {
            let (mut vm, host) = probe_grain.start();
            grain_support::fence_next_snapshot(&probe_grain.store);
            assert_error(probe(&mut vm, "get"));
            assert_eq!(host.info().stale_epoch_kills, 1);
            assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 50);
        }
        let load = || {
            let loaded = probe_grain
                .store
                .inner
                .fence_bump_and_load(&CommitProbe::key(), 1);
            let loaded = loaded.expect("load");
            (loaded.snapshot.expect("snapshot"), loaded.journal)
        };
        let (snapshot, journal) = load();
        assert_eq!(snapshot.last_turn_seq, 1);
        assert_eq!(snapshot.dedup_entries.len(), 1, "the call's receipt");
        assert_eq!(journal.len(), 2, "only the turn of `get`: {journal:?}");
        let (mut vm, _host) = probe_grain.start();
        assert_eval_ok(&mut vm, "commit_probe", "persist_once");
        assert_eq!(load().1, journal, "the retry ran no turn");
    }
}

/// An activation that finds itself fenced while it acknowledges a reminder stops, both after
/// the reminder's turn and when an earlier activation already ran it.
#[test]
fn beam_fenced_acknowledgement_stops_the_activation() {
    let probe_grain = CommitProbe::compile("journal");
    probe_grain.seed_reminder();
    let (mut vm, host) = probe_grain.start();
    let mut now = 10;
    for kills in [1, 2] {
        probe_grain.fence_next_ack();
        wait_until("the activation stops", || {
            host.tick_due_reminders(now);
            now += 1_000;
            host.info().stale_epoch_kills == kills
        });
        assert_eq!(eval_int(&mut vm, "commit_probe", "get"), 100, "ran once");
        assert_eq!(probe_grain.reminders(), 1);
        probe_grain.store.unhook();
    }
}

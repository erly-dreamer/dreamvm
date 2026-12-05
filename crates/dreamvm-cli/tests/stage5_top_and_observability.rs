#![forbid(unsafe_code)]
//! End-to-end Stage 5 runtime tests using real OTP-compiled `.beam` fixtures:
//! - `dreamvm:top/0,1`, `dreamvm_native:{spawn_link/2,3, build_info/0}`, `dreamvm_sim:clear_fs_faults/0`
//! - `dreamvm top` (`--json`, `--native`, `--sort`, `--limit`, `--dump`)
//! - Wave G3 runtime observability:
//!   - `trace:session_create/3` `#{budget => {max_queue, N}}` dropping excess events & reporting `{dropped, N}`
//!   - `trace:process/4` accepts `[running_ports]`, while `process_info(Pid, running_ports)` -> `badarg`
//!   - `erlang:statistics(runtime | context_switches | io)`.

mod support;

use std::fs;
use std::process::Command;
use std::time::Duration;

use dreamvm_host_runtime::logging::crashdump::{
    CrashDump, MemoryStats, NativeActorEntry, ProcessInfo, SchedulerInfo, WaitProfileEntry,
    write_crashdump,
};
use dreamvm_host_runtime::{NoMessage, ShutdownOutcome, TypedGenServer, Vm, VmConfig, atom};
use dreamvm_test::toolchain::{OtpInstallation, output_bounded};
use erly_symbols::Atom;
use serde_json::Value;

fn compile_erl_to_ebin(erl_path: &std::path::Path, ebin: &std::path::Path) {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let erlc = otp.executable("erlc").expect("erlc");
    let mut cmd = Command::new(&erlc);
    cmd.arg("+debug_info").arg("-o").arg(ebin).arg(erl_path);
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "erlc {} failed:\nstdout:\n{}\nstderr:\n{}",
        erl_path.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn top_native_wrappers_sim_and_wave_g3_trace_budgets_via_real_beams() {
    let tmp = support::tempdir("stage5-observability");
    let ebin = tmp.join("ebin");
    fs::create_dir_all(&ebin).unwrap();

    let grain_erl = tmp.join("obs_sample_grain.erl");
    fs::write(
        &grain_erl,
        r#"-module(obs_sample_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3]).

activate(_Id, fresh) ->
    {ok, 10};
activate(_Id, {snapshot, S}) ->
    {ok, S}.

handle_call({add, N}, _From, S) ->
    {reply, S + N, S + N};
handle_call(get, _From, S) ->
    {reply, S, S}.
"#,
    )
    .unwrap();
    compile_erl_to_ebin(&grain_erl, &ebin);

    let probe_erl = tmp.join("obs_probe.erl");
    fs::write(
        &probe_erl,
        r#"-module(obs_probe).
-export([run_all/0]).

run_all() ->
    %% 1. dreamvm:top/0 and dreamvm:top/1 (including grains => true)
    Top0 = dreamvm:top(),
    true = is_map(Top0),
    true = maps:is_key(schedulers, Top0),
    true = maps:is_key(memory, Top0),
    true = maps:is_key(processes, Top0),
    false = maps:is_key(grains, Top0),
    TopLim = dreamvm:top(#{sort => memory, limit => 2, native_only => false}),
    true = length(maps:get(processes, TopLim)) =< 2,
    TopNat = dreamvm:top([{native_only, true}, {sort, mailbox}]),
    true = is_list(maps:get(processes, TopNat)),
    %% Process rows rank by time spent executing; per-process reductions are not sampled.
    [Busiest] = maps:get(processes, dreamvm:top(#{sort => executing, limit => 1})),
    true = is_integer(maps:get(executing_us, Busiest)),
    false = maps:is_key(reductions, Busiest),
    ok = dreamvm_grain:register_type(obs_sample_grain, #{durability => snapshot}),
    17 = dreamvm_grain:call({obs_sample_grain, <<"g1">>}, {add, 7}),
    TopGrains = dreamvm:top(#{grains => true, limit => 5}),
    GrainsMap = maps:get(grains, TopGrains),
    true = (maps:get(registered_types, GrainsMap) >= 1),
    true = (maps:get(active_grains, GrainsMap) >= 1),
    [Hot0] = [H || H <- maps:get(hot_grains, GrainsMap),
                   maps:get(grain_type, H) =:= obs_sample_grain],
    true = is_pid(maps:get(pid, Hot0)),
    true = (maps:get(turns, Hot0) >= 1),

    %% 2. dreamvm:build_info/0, dreamvm_native:spawn_link/2,3, dreamvm_sim:clear_fs_faults/0
    BI0 = dreamvm:build_info(),
    true = is_map(BI0),
    true = try dreamvm_native:spawn_link(missing_rust_service_type, []) of
        _ -> false
    catch
        error:{unknown_native_type, missing_rust_service_type, _} -> true
    end,
    true = try dreamvm_native:spawn_link(missing_rust_service_type, [], reg_missing) of
        _ -> false
    catch
        error:{unknown_native_type, missing_rust_service_type, _} -> true
    end,
    {error, not_in_simulation} = dreamvm_sim:clear_fs_faults(),

    %% 3. Wave G3: trace:session_create/3 #{budget => {max_queue, 3}}
    Self = self(),
    %% On `go`, the tracer reports how many retained trace events record a
    %% `{msg, _}` send to `Sink`, and how many other messages it holds.
    Tracer = spawn_link(fun() ->
        receive {go, TestPid, SinkPid} ->
            timer:sleep(20),
            {Kept, Other} = obs_drain(SinkPid, 0, 0),
            TestPid ! {tracer_retained, Kept, Other}
        end
    end),
    S = trace:session_create(g3_budget_test, Tracer, #{budget => {max_queue, 3}}),
    1 = trace:process(S, Self, true, [send]),
    Sink = spawn(fun() -> receive after 200 -> ok end end),
    [Sink ! {msg, I} || I <- lists:seq(1, 20)],
    {dropped, DroppedCount} = trace:info(S, trace, dropped),
    true = (DroppedCount > 0),
    SessionMeta = trace:session_info(S),
    true = proplists:get_value(dropped, SessionMeta) =:= DroppedCount,
    true = proplists:get_value(max_queue, SessionMeta) =:= 3,
    %% Stop tracing first so the `go` send cannot add an event of its own.
    1 = trace:process(S, Self, false, [send]),
    Tracer ! {go, Self, Sink},
    {Retained, 0} = receive {tracer_retained, K, O} -> {K, O} after 2000 -> timeout end,
    %% The tracer is blocked on `go` while the 20 sends are traced, so each send
    %% event is either retained in its queue or counted as dropped.
    true = (Retained >= 1 andalso Retained =< 3),
    20 = Retained + DroppedCount,
    true = trace:session_destroy(S),

    %% 4. running_ports trace flag + process_info(self(), running_ports) badarg parity
    S2 = trace:session_create(g3_rports, Self, []),
    1 = trace:process(S2, Self, true, [running_ports]),
    {flags, [running_ports]} = trace:info(S2, Self, flags),
    true = trace:session_destroy(S2),
    BadargOk = try process_info(Self, running_ports) of
        _ -> false
    catch
        error:badarg -> true
    end,
    true = BadargOk,

    %% 5. erlang:statistics(runtime | context_switches | io)
    {RtTotal, RtDelta} = erlang:statistics(runtime),
    true = (is_integer(RtTotal) andalso RtTotal >= 0 andalso is_integer(RtDelta) andalso RtDelta >= 0),
    {CtxSwitches, 0} = erlang:statistics(context_switches),
    true = (is_integer(CtxSwitches) andalso CtxSwitches >= 1),
    {{input, InBytes}, {output, OutBytes}} = erlang:statistics(io),
    true = (is_integer(InBytes) andalso InBytes >= 0 andalso is_integer(OutBytes) andalso OutBytes >= 0),
    ok.

obs_drain(Sink, Kept, Other) ->
    receive
        {trace, _, send, {msg, _}, Sink} -> obs_drain(Sink, Kept + 1, Other);
        _ -> obs_drain(Sink, Kept, Other + 1)
    after 0 -> {Kept, Other}
    end.
"#,
    )
    .unwrap();
    compile_erl_to_ebin(&probe_erl, &ebin);

    let bin = support::dream_bin();
    let mut cmd = Command::new(&bin);
    cmd.args(["run", "--pa"])
        .arg(&ebin)
        .arg(ebin.join("obs_probe.beam"))
        .arg("obs_probe:run_all/0");
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "obs_probe:run_all/0 failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok");
}

#[test]
fn dreamvm_top_cli_supports_local_vm_and_offline_dump_with_native_filter_and_sort() {
    let bin = support::dream_bin();

    // 1. Live local VM invocation (`dreamvm top --grains --json --limit 5` & human table).
    let mut local_cmd = Command::new(&bin);
    local_cmd.args(["top", "--grains", "--json", "--limit", "5"]);
    let local_out = output_bounded(&mut local_cmd, Duration::from_secs(10));
    assert!(
        local_out.status.success(),
        "dreamvm top --grains --json failed:\nstderr:\n{}",
        String::from_utf8_lossy(&local_out.stderr)
    );
    let local_json: Value = serde_json::from_slice(&local_out.stdout).expect("valid top JSON");
    assert_eq!(local_json["source"], "local");
    assert!(local_json["schedulers"].as_array().is_some());
    assert!(local_json["grains"].is_object());
    assert!(local_json["grains"]["hot_grains"].as_array().is_some());

    let mut table_cmd = Command::new(&bin);
    table_cmd.args(["top", "--grains", "--limit", "5"]);
    let table_out = output_bounded(&mut table_cmd, Duration::from_secs(10));
    assert!(
        table_out.status.success(),
        "dreamvm top --grains failed:\nstderr:\n{}",
        String::from_utf8_lossy(&table_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&table_out.stdout).contains("grains: types="),
        "expected grains summary line in human top output, got:\n{}",
        String::from_utf8_lossy(&table_out.stdout)
    );

    // 2. Offline `--dump` mode verifying `--native` filter, `--sort memory`, and `--limit`.
    let tmp = support::tempdir("stage5-top-dump");
    let dump_path = tmp.join("snap.dump.cbor");
    let mut dump = CrashDump::new("top_test", "2026-11-24T00:00:00Z", "DREAM 0.1.0-dev");
    dump.schedulers.push(SchedulerInfo {
        id: 1,
        current_process: Some("<0.10.0>".to_owned()),
        run_queue_len: Some(2),
        reductions: Some(12_000),
        turns: Some(40),
    });
    dump.memory = Some(MemoryStats {
        total: Some(10_240),
        processes: Some(4_096),
        code: Some(2_048),
        ..Default::default()
    });
    // The BEAM process is the largest row, so only the `--native` filter can
    // make a native process the top `--sort memory` row.
    dump.processes.push(ProcessInfo {
        pid: "<0.10.0>".to_owned(),
        registered_name: Some("beam_worker".to_owned()),
        state: "Running".to_owned(),
        spawned_as: None,
        current_function: Some("demo:loop/1".to_owned()),
        reductions: Some(9_000),
        stack_heap_words: Some(100_000),
        message_queue_len: Some(12),
    });
    dump.processes.push(ProcessInfo {
        pid: "<0.20.0>".to_owned(),
        registered_name: Some("rust_small".to_owned()),
        state: "Waiting".to_owned(),
        spawned_as: None,
        current_function: None,
        reductions: Some(100),
        stack_heap_words: Some(32),
        message_queue_len: Some(1),
    });
    dump.processes.push(ProcessInfo {
        pid: "<0.30.0>".to_owned(),
        registered_name: Some("rust_big".to_owned()),
        state: "Waiting".to_owned(),
        spawned_as: None,
        current_function: None,
        reductions: Some(50),
        stack_heap_words: Some(64),
        message_queue_len: Some(3),
    });
    dump.native_actors.push(NativeActorEntry {
        pid: "<0.20.0>".to_owned(),
        type_name: "small_svc".to_owned(),
        home: "async".to_owned(),
        vm_heap_bytes: 256,
        rust_heap_bytes: 512,
        suspend_point: "await_mailbox".to_owned(),
        held_resources: Vec::new(),
        inspected_state: None,
        panic_backtrace: None,
    });
    dump.native_actors.push(NativeActorEntry {
        pid: "<0.30.0>".to_owned(),
        type_name: "big_svc".to_owned(),
        home: "thread".to_owned(),
        vm_heap_bytes: 512,
        rust_heap_bytes: 65_536,
        suspend_point: "await_mailbox".to_owned(),
        held_resources: Vec::new(),
        inspected_state: None,
        panic_backtrace: None,
    });
    dump.wait_profiles.push(WaitProfileEntry {
        pid: "<0.30.0>".to_owned(),
        executing_ns: 7_000,
        run_queue_wait_ns: 0,
        receive_wait_ns: 0,
        trap_offload_wait_ns: 0,
    });
    let file = fs::File::create(&dump_path).unwrap();
    write_crashdump(&dump, file).expect("write crashdump");

    let mut dump_cmd = Command::new(&bin);
    dump_cmd
        .args([
            "top", "--native", "--sort", "memory", "--limit", "1", "--json", "--dump",
        ])
        .arg(&dump_path);
    let dump_out = output_bounded(&mut dump_cmd, Duration::from_secs(15));
    assert!(
        dump_out.status.success(),
        "dreamvm top --dump failed:\nstderr:\n{}",
        String::from_utf8_lossy(&dump_out.stderr)
    );
    let dj: Value = serde_json::from_slice(&dump_out.stdout).expect("valid dump top JSON");
    assert_eq!(dj["total_processes"], 3);
    assert_eq!(dj["native_processes"], 2);
    assert_eq!(dj["total_reductions"], 12_000);
    assert_eq!(dj["schedulers"][0]["turns"], 40);
    let procs = dj["processes"].as_array().unwrap();
    assert_eq!(procs.len(), 1);
    assert_eq!(procs[0]["pid"], "<0.30.0>");
    assert_eq!(procs[0]["is_native"], true);
    assert_eq!(procs[0]["rust_heap_bytes"], 65_536);
    assert_eq!(procs[0]["executing_us"], 7);
}

/// A process the VM runs natively in Rust.
struct DumpVault;

impl TypedGenServer for DumpVault {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;
}

/// `dreamvm top --dump` reads a summary snapshot written by a running VM: the
/// tier bounds the process rows, yet the header still counts every process,
/// the native process, and the reductions the schedulers ran.
#[test]
fn dreamvm_top_dump_reads_a_live_summary_snapshot() {
    let tmp = support::tempdir("stage5-top-live-dump");
    let snapshot = tmp.join("live.dump.cbor");
    let probe_erl = tmp.join("top_dump_probe.erl");
    fs::write(
        &probe_erl,
        format!(
            r#"-module(top_dump_probe).
-export([snapshot/1]).

snapshot(Vault) ->
    Vault ! poke,
    receive after 50 -> ok end,
    Native = dreamvm:top([{{native_only, true}}, {{sort, mailbox}}]),
    NativePids = [maps:get(pid, P) || P <- maps:get(processes, Native)],
    true = lists:member(Vault, NativePids),
    false = lists:member(self(), NativePids),
    Pids = [spawn(fun() -> receive stop -> ok end end) || _ <- lists:seq(1, 80)],
    Written = dreamvm:snapshot(#{{tier => summary, path => <<"{}">>}}),
    [Pid ! stop || Pid <- Pids],
    Written.
"#,
            snapshot.display()
        ),
    )
    .unwrap();
    compile_erl_to_ebin(&probe_erl, &tmp);
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(fs::read(tmp.join("top_dump_probe.beam")).unwrap()),
    )
    .expect("VM boots");
    let node = vm.node();
    let vault = node
        .spawn_service_once_blocking(DumpVault)
        .expect("native service spawns");
    let written: Atom = node
        .eval_blocking(
            "top_dump_probe",
            "snapshot",
            &[vault.pid()],
            Duration::from_secs(10),
        )
        .expect("dreamvm:snapshot/1");
    assert_eq!(written, atom("ok"));
    assert!(vault.exit("shutdown"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    let top = |extra: &[&str]| -> Value {
        let mut cmd = Command::new(support::dream_bin());
        cmd.args(["top", "--json", "--limit", "500"])
            .args(extra)
            .arg("--dump")
            .arg(&snapshot);
        let out = output_bounded(&mut cmd, Duration::from_secs(15));
        assert!(
            out.status.success(),
            "dreamvm top --dump failed:\nstderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("valid dump top JSON")
    };
    let all = top(&[]);
    let rows = all["processes"].as_array().unwrap().len() as u64;
    let total = all["total_processes"].as_u64().unwrap();
    assert!(
        total > 80 && rows < total,
        "summary rows {rows} must be bounded below the {total} live processes"
    );
    assert_eq!(all["native_processes"], 1);
    assert!(all["total_reductions"].as_u64().unwrap() > 0, "{all}");

    let native = top(&["--native"]);
    let native_rows = native["processes"].as_array().unwrap();
    assert_eq!(native_rows.len(), 1, "{native}");
    assert_eq!(native_rows[0]["is_native"], true);
}

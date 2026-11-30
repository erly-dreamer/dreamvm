//! Differential sweep: headless observability data backends.
//!
//! Covers `observer_backend` (the data spine of the Observer GUI and etop),
//! `etop` (text report structure + sort key ordering), and `os_mon` /
//! `cpu_sup` / `memsup` / `disksup` (OS-resource monitoring back-end).
//!
//! ## Method
//!
//! Each probe runs as an escript on the pinned OTP (the oracle) and on DREAM.
//! The probes emit `KEY=VALUE` lines that are compared structurally. Values
//! that are host-specific (load averages, byte counts, per-CPU percentages)
//! are checked for TYPE and PLAUSIBILITY only; exact values are not compared.
//! Shapes that OTP guarantees (key presence, tuple arity, proplist structure)
//! are asserted byte-for-byte.
//!
//! ## Known documented deviations (not flagged as failures)
//!
//! - `memsup:get_memory_data/0` `Worst` field is `undefined` in DREAM.
//!   OTP with the gen_server running returns `{WorstPid, WorstBytes}`.
//!   DREAM serves the `memsup_system_only` shape; this is documented in
//!   `dreamvm-bif-io` os_mon contract and `docs/reference/otp-parity-gaps.md`.
//!   The test probes the shape with `application:ensure_all_started(os_mon)`
//!   and asserts the triple arity + that Total and Allocated are plausible;
//!   Worst is not compared across OTP/DREAM.
//!
//! OTP citation: the pinned OTP.

#[allow(unused_imports)]
use crate::support;

use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
use support::{TempFile, executable_tempfile};

// ---------------------------------------------------------------------------
// Infrastructure helpers
// ---------------------------------------------------------------------------

fn write_escript(tag: &str, body: &str) -> TempFile {
    executable_tempfile(&format!("obsmon-{tag}"), ".escript", body)
}

fn run_escript_simple(bin: &Path, prefix_args: &[&str], script: &Path) -> String {
    let scratch = support::tempdir("observer-backend-probe");
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args)
        .arg(script)
        .current_dir(&scratch)
        .env("RUST_LOG", "off");
    // K-A chunk 6: scheduler-counter-sensitive suite -- pin the dream VM to a
    // single scheduler so the N=cores default does not perturb the counters
    // (DREAMVM_SCHEDULERS outranks the debug test-pin; OTP escript ignores it).
    cmd.env("DREAMVM_SCHEDULERS", "1");
    let out = cmd.output().expect("spawn escript");
    assert!(
        out.status.success(),
        "escript {script:?} under {bin:?} exits {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct EtopReport<'a> {
    header: &'a str,
    rows: Vec<&'a str>,
}

fn is_rule(line: &str, rule: char) -> bool {
    let line = line.trim();
    line.len() >= 20 && line.chars().all(|ch| ch == rule)
}

fn etop_column_value(header: &str, row: &str, column: &str) -> Option<u64> {
    let column_end = header.find(column)? + column.len();
    row.get(..column_end)?
        .split_whitespace()
        .next_back()?
        .parse()
        .ok()
}

/// Find the first complete etop report, from its opening system section
/// through its closing double rule.
fn complete_etop_report(stdout: &str) -> Option<EtopReport<'_>> {
    let lines = stdout.lines().collect::<Vec<_>>();
    for (header_at, header) in lines.iter().enumerate() {
        if !(header.contains("Pid")
            && header.contains("Reds")
            && header.contains("Memory")
            && header.contains("MsgQ")
            && header.contains("Current"))
        {
            continue;
        }
        let Some(opening_at) = lines[..header_at]
            .iter()
            .rposition(|line| is_rule(line, '='))
        else {
            continue;
        };
        let system = &lines[opening_at + 1..header_at];
        if !system.iter().any(|line| line.contains('@'))
            || !system.iter().any(|line| line.contains("Load:"))
        {
            continue;
        }
        let separator_at = header_at + 1;
        if !lines
            .get(separator_at)
            .is_some_and(|line| is_rule(line, '-'))
        {
            continue;
        }
        let Some(closing_at) = lines[separator_at + 1..]
            .iter()
            .position(|line| is_rule(line, '='))
            .map(|offset| separator_at + 1 + offset)
        else {
            continue;
        };
        let rows = lines[separator_at + 1..closing_at]
            .iter()
            .copied()
            .filter(|line| line.trim_start().starts_with('<'))
            .filter(|line| {
                etop_column_value(header, line, "Reds").is_some()
                    && etop_column_value(header, line, "Memory").is_some()
            })
            .collect::<Vec<_>>();
        if rows.len() >= 2 {
            return Some(EtopReport { header, rows });
        }
    }
    None
}

struct EtopRun {
    stdout: String,
    stderr: String,
    status: ExitStatus,
    completed_report: bool,
    timed_out: bool,
}

/// Run etop until one complete report is visible, or until it exits or reaches
/// its existing wall-clock cap. Both pipes are drained while the child runs.
fn run_until_complete_report(mut cmd: Command, cap: Duration) -> EtopRun {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn child");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");

    let stdout_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let stdout_drain = {
        let buf = stdout_buf.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.lock().unwrap().extend_from_slice(&chunk[..n]),
                }
            }
        })
    };
    let stderr_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let stderr_drain = {
        let buf = stderr_buf.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.lock().unwrap().extend_from_slice(&chunk[..n]),
                }
            }
        })
    };

    let deadline = Instant::now() + cap;
    let (status, timed_out) = loop {
        let complete = {
            let bytes = stdout_buf.lock().unwrap();
            complete_etop_report(&String::from_utf8_lossy(&bytes)).is_some()
        };
        if complete {
            let _ = child.kill();
            break (child.wait().expect("reap completed etop probe"), false);
        }
        match child.try_wait().expect("poll etop probe") {
            Some(status) => break (status, false),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                break (child.wait().expect("reap timed-out etop probe"), true);
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    stdout_drain.join().expect("join etop stdout drain");
    stderr_drain.join().expect("join etop stderr drain");
    let stdout = String::from_utf8_lossy(&stdout_buf.lock().unwrap()).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_buf.lock().unwrap()).into_owned();
    // Completeness comes from the drained output, so a report whose last bytes
    // arrive as the child exits still counts; the termination reason stays separate.
    let completed_report = complete_etop_report(&stdout).is_some();
    EtopRun {
        stdout,
        stderr,
        status,
        completed_report,
        timed_out,
    }
}

fn etop_column(report: &EtopReport<'_>, column: &str) -> Vec<u64> {
    report
        .rows
        .iter()
        .map(|row| {
            etop_column_value(report.header, row, column)
                .unwrap_or_else(|| panic!("cannot parse {column} from etop row {row:?}"))
        })
        .collect()
}

fn check_etop_output(label: &str, run: &EtopRun, sort_column: &str) {
    assert!(
        run.completed_report,
        "{label}: no complete etop report (timed_out={}, status={})\nstdout:\n{}\nstderr:\n{}",
        run.timed_out, run.status, run.stdout, run.stderr,
    );
    let report = complete_etop_report(&run.stdout)
        .expect("the completed-report runner and checker share one predicate");
    for word in ["Pid", "Reds", "Memory", "MsgQ", "Current"] {
        assert!(
            report.header.contains(word),
            "{label}: column header missing {word:?} in {:?}\nstdout:\n{}\nstderr:\n{}",
            report.header,
            run.stdout,
            run.stderr,
        );
    }
    let values = etop_column(&report, sort_column);
    assert!(
        values.windows(2).all(|pair| pair[0] >= pair[1]),
        "{label}: {sort_column} rows are not nonincreasing: {values:?}\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr,
    );
}

fn line_value<'a>(stdout: &'a str, key: &str) -> Option<&'a str> {
    stdout
        .lines()
        .find(|l| l.starts_with(key))
        .map(|l| l[key.len()..].trim())
}

// ---------------------------------------------------------------------------
// observer_backend data path
// ---------------------------------------------------------------------------

/// Probe the headless `observer_backend` data surface in depth:
/// - `sys_info/0`: all documented keys present + types
/// - `get_table_list/2`: ETS entry proplist keys + types
/// - `get_port_list/0`: returns a list
/// - `get_socket_list/0`: returns a list (may be empty without esock)
/// - `procs_info/1`: sends chunks; reassembled list is non-empty
/// - `etop_collect/1`: correct #etop_info record arity + field types
/// - `fetch_stats/2`: periodic stats loop produces the right message shape
const OBSERVER_BACKEND_DEEP_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% sys_info/0 -- required keys per observer_backend.erl sys_info/0 source.
    Info = observer_backend:sys_info(),
    io:format("sys_info_is_list=~p~n", [is_list(Info)]),
    io:format("sys_info_len_gt10=~p~n", [length(Info) > 10]),
    RequiredKeys = [uptime, run_queue, io_input, io_output,
                    logical_processors, schedulers, otp_release, version,
                    system_architecture, smp_support, threads, process_count,
                    atom_limit, port_limit, ets_count],
    HasAll = lists:all(fun(K) -> lists:keymember(K, 1, Info) end, RequiredKeys),
    io:format("sys_info_has_required_keys=~p~n", [HasAll]),
    {uptime, UptimeV} = lists:keyfind(uptime, 1, Info),
    io:format("sys_info_uptime_is_nonneg_int=~p~n",
              [is_integer(UptimeV) andalso UptimeV >= 0]),
    {process_count, PcV} = lists:keyfind(process_count, 1, Info),
    io:format("sys_info_process_count_pos=~p~n",
              [is_integer(PcV) andalso PcV > 0]),

    %% get_table_list/2 ETS -- list of proplists; each has the documented keys.
    Tables = observer_backend:get_table_list(ets, []),
    io:format("get_table_list_is_list=~p~n", [is_list(Tables)]),
    io:format("get_table_list_nonempty=~p~n", [length(Tables) > 0]),
    TabKeys = [name, id, protection, owner, size, type, keypos,
               heir, memory, compressed, fixed],
    TabHasAll = lists:all(
                    fun(Tab) ->
                        lists:all(fun(K) -> lists:keymember(K, 1, Tab) end,
                                  TabKeys)
                    end,
                    Tables),
    io:format("tab_entries_have_required_keys=~p~n", [TabHasAll]),
    %% memory value in the tab entry is a non-negative integer (bytes).
    MemOk = lists:all(
                fun(Tab) ->
                    {memory, M} = lists:keyfind(memory, 1, Tab),
                    is_integer(M) andalso M >= 0
                end,
                Tables),
    io:format("tab_memory_values_are_nonneg_int=~p~n", [MemOk]),

    %% get_port_list/0 -- list (may be empty in a stripped escript).
    Ports = observer_backend:get_port_list(),
    io:format("get_port_list_is_list=~p~n", [is_list(Ports)]),

    %% get_socket_list/0 -- list (empty without esock; that is correct).
    Socks = observer_backend:get_socket_list(),
    io:format("get_socket_list_is_list=~p~n", [is_list(Socks)]),

    %% procs_info/1 -- spawns a process that sends {procs_info, Pid, Chunk}
    %% messages.  Reassembled list must be non-empty (at least one process).
    Self = self(),
    {Worker, WorkerRef} =
        spawn_monitor(fun() -> observer_backend:procs_info(Self) end),
    {Completion, ProcInfo} = collect_procs_info(Worker, WorkerRef, []),
    io:format("procs_info_completed=~p~n", [Completion =:= normal]),
    io:format("procs_info_is_list=~p~n", [is_list(ProcInfo)]),
    io:format("procs_info_nonempty=~p~n", [length(ProcInfo) > 0]),

    %% etop_collect/1 -- sends {CollectorPid, #etop_info{...}} to us.
    %% Record layout (OTP 29 observer_backend.hrl):
    %%   {etop_info, now, n_procs, wall_clock, runtime, run_queue,
    %%    alloc_areas, memi, procinfo}   -- 9-element tuple.
    spawn(fun() -> observer_backend:etop_collect(Self) end),
    receive
        {_Pid, EtopInfo} when is_tuple(EtopInfo) ->
            io:format("etop_collect_received=true~n"),
            io:format("etop_info_tag=~p~n",
                      [element(1, EtopInfo) =:= etop_info]),
            io:format("etop_info_arity=~p~n", [tuple_size(EtopInfo) =:= 9]),
            Now = element(2, EtopInfo),
            io:format("etop_now_is_triple=~p~n",
                      [is_tuple(Now) andalso tuple_size(Now) =:= 3]),
            NPr = element(3, EtopInfo),
            io:format("etop_n_procs_pos=~p~n",
                      [is_integer(NPr) andalso NPr > 0]),
            Memi = element(8, EtopInfo),
            io:format("etop_memi_is_list=~p~n", [is_list(Memi)]),
            MemiKeys = [total, processes, ets, atom, code, binary],
            io:format("etop_memi_has_keys=~p~n",
                      [lists:all(fun(K) -> lists:keymember(K, 1, Memi) end,
                                 MemiKeys)]),
            ProcList = element(9, EtopInfo),
            io:format("etop_procinfo_is_list=~p~n", [is_list(ProcList)]),
            io:format("etop_procinfo_nonempty=~p~n", [length(ProcList) > 0]),
            case ProcList of
                [PI|_] ->
                    io:format("proc_tag_ok=~p~n",
                              [element(1, PI) =:= etop_proc_info]),
                    io:format("proc_arity=~p~n", [tuple_size(PI) =:= 8]),
                    io:format("proc_pid_is_pid=~p~n",
                              [is_pid(element(2, PI))]),
                    io:format("proc_mem_nonneg=~p~n",
                              [is_integer(element(3, PI)) andalso
                               element(3, PI) >= 0]),
                    io:format("proc_reds_nonneg=~p~n",
                              [is_integer(element(4, PI)) andalso
                               element(4, PI) >= 0]),
                    MQ = element(8, PI),     % etop_proc_info.mq = element 8
                    io:format("proc_mq_nonneg=~p~n",
                              [is_integer(MQ) andalso MQ >= 0]);
                [] ->
                    io:format("proc_tag_ok=no_procs~n"),
                    io:format("proc_arity=no_procs~n"),
                    io:format("proc_pid_is_pid=no_procs~n"),
                    io:format("proc_mem_nonneg=no_procs~n"),
                    io:format("proc_reds_nonneg=no_procs~n"),
                    io:format("proc_mq_nonneg=no_procs~n")
            end
    after 10000 ->
        io:format("etop_collect_received=timeout~n")
    end,

    %% fetch_stats/2 -- the periodic stats loop used by Observer's System tab.
    %% We start a collector with a 100 ms interval, get the first stats
    %% message, then kill the fetcher.
    Me = self(),
    Collector = spawn(fun() ->
        receive
            {stats, 1, _Sched, IoStats, MemStats} ->
                Me ! {got_stats, IoStats, MemStats}
        after 5000 ->
            Me ! stats_timeout
        end
    end),
    Fetcher = spawn(fun() ->
        observer_backend:fetch_stats(Collector, 100)
    end),
    receive
        {got_stats, IoStats, MemStats} ->
            exit(Fetcher, kill),
            io:format("fetch_stats_got_msg=true~n"),
            %% IoStats = {{input, Bytes}, {output, Bytes}} per erlang:statistics(io).
            io:format("fetch_stats_io_is_tuple=~p~n", [is_tuple(IoStats)]),
            io:format("fetch_stats_mem_is_list=~p~n", [is_list(MemStats)]);
        stats_timeout ->
            exit(Fetcher, kill),
            io:format("fetch_stats_got_msg=timeout~n"),
            io:format("fetch_stats_io_is_tuple=timeout~n"),
            io:format("fetch_stats_mem_is_list=timeout~n")
    after 8000 ->
        exit(Fetcher, kill),
        io:format("fetch_stats_got_msg=timeout~n"),
        io:format("fetch_stats_io_is_tuple=timeout~n"),
        io:format("fetch_stats_mem_is_list=timeout~n")
    end,
    halt(0).

%% Chunks are taken only from the worker this probe started. The worker ends
%% after its last chunk, and that chunk precedes the 'DOWN' message from the
%% same sender, so the 'DOWN' is the completion signal; a deadline is reported
%% as `timeout` and never as completion.
collect_procs_info(Worker, WorkerRef, Acc) ->
    receive
        {procs_info, Worker, Chunk} ->
            collect_procs_info(Worker, WorkerRef, Acc ++ Chunk);
        {'DOWN', WorkerRef, process, Worker, Reason} ->
            {Reason, Acc}
    after 8000 ->
        {timeout, Acc}
    end.
"#;

/// DREAM's observer_backend data surface matches the pinned OTP on all structural
/// predicates: sys_info key set + types, get_table_list entry shape, procs_info
/// chunk delivery, etop_collect record layout (#etop_info + #etop_proc_info),
/// and fetch_stats message shape.
#[test]
fn dream_observer_backend_deep_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: observer_backend deep sweep requires mise-pinned OTP");
        return;
    };
    let script = write_escript("obs-deep", OBSERVER_BACKEND_DEEP_PROBE);
    let otp_out = run_escript_simple(&support::tool_bin(&otp_root, "escript"), &[], &script);
    let dream_out = run_escript_simple(&support::dream_bin(), &["escript"], &script);

    for key in &[
        "sys_info_is_list=",
        "sys_info_len_gt10=",
        "sys_info_has_required_keys=",
        "sys_info_uptime_is_nonneg_int=",
        "sys_info_process_count_pos=",
        "get_table_list_is_list=",
        "get_table_list_nonempty=",
        "tab_entries_have_required_keys=",
        "tab_memory_values_are_nonneg_int=",
        "get_port_list_is_list=",
        "get_socket_list_is_list=",
        "procs_info_completed=",
        "procs_info_is_list=",
        "procs_info_nonempty=",
        "etop_collect_received=",
        "etop_info_tag=",
        "etop_info_arity=",
        "etop_now_is_triple=",
        "etop_n_procs_pos=",
        "etop_memi_is_list=",
        "etop_memi_has_keys=",
        "etop_procinfo_is_list=",
        "etop_procinfo_nonempty=",
        "proc_tag_ok=",
        "proc_arity=",
        "proc_pid_is_pid=",
        "proc_mem_nonneg=",
        "proc_reds_nonneg=",
        "proc_mq_nonneg=",
        "fetch_stats_got_msg=",
        "fetch_stats_io_is_tuple=",
        "fetch_stats_mem_is_list=",
    ] {
        // Every promised row must be present with the success value on both
        // sides; equal absence, equal `false` verdicts and equal timeouts are
        // not agreement.
        for (label, out) in [("otp", &otp_out), ("dream", &dream_out)] {
            assert_eq!(
                line_value(out, key),
                Some("true"),
                "observer_backend {label} did not report {key}true\n\
                 otp:\n{otp_out}\n\
                 dream:\n{dream_out}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// os_mon application + memsup / disksup / cpu_sup
// ---------------------------------------------------------------------------

/// Probes the os_mon application start/stop and the full public API surface
/// of memsup, disksup, and cpu_sup with os_mon running.
///
/// The `memsup:get_memory_data/0` `Worst` field is NOT compared between
/// OTP and DREAM: OTP returns `{WorstPid, WorstBytes}` from the process scan;
/// DREAM returns `undefined` (documented deviation, backlog.md). Everything
/// else -- tuple arity, total/allocated types + plausibility, proplist key
/// set, disk tuple shapes -- is compared structurally.
const OS_MON_APPLICATION_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% Start os_mon (also starts kernel and stdlib as deps).
    case application:ensure_all_started(os_mon) of
        {ok, _Started} ->
            io:format("os_mon_started=true~n");
        {error, Reason} ->
            io:format("os_mon_started=~p~n", [Reason]),
            halt(1)
    end,

    %% memsup:get_memory_data/0 -- {Total, Allocated, Worst}.
    MemData = memsup:get_memory_data(),
    io:format("mem_data_arity=~p~n",
              [is_tuple(MemData) andalso tuple_size(MemData) =:= 3]),
    case MemData of
        {Total, Alloc, _Worst} ->
            io:format("mem_total_is_int=~p~n", [is_integer(Total)]),
            io:format("mem_alloc_is_int=~p~n", [is_integer(Alloc)]),
            io:format("mem_total_positive=~p~n", [Total > 0]),
            io:format("mem_alloc_nonneg=~p~n", [Alloc >= 0]),
            io:format("mem_alloc_le_total=~p~n", [Alloc =< Total]);
        _ ->
            io:format("mem_total_is_int=bad~n"),
            io:format("mem_alloc_is_int=bad~n"),
            io:format("mem_total_positive=bad~n"),
            io:format("mem_alloc_nonneg=bad~n"),
            io:format("mem_alloc_le_total=bad~n")
    end,

    %% memsup:get_system_memory_data/0 -- [{atom(), bytes}] proplist.
    SysMem = memsup:get_system_memory_data(),
    io:format("sysmem_is_list=~p~n", [is_list(SysMem)]),
    io:format("sysmem_nonempty=~p~n", [length(SysMem) > 0]),
    RequiredMemKeys = [total_memory, free_memory, system_total_memory],
    HasMemKeys = lists:all(
                     fun(K) -> lists:keymember(K, 1, SysMem) end,
                     RequiredMemKeys),
    io:format("sysmem_has_required_keys=~p~n", [HasMemKeys]),
    case lists:keyfind(total_memory, 1, SysMem) of
        {total_memory, TM} ->
            io:format("sysmem_total_positive=~p~n",
                      [is_integer(TM) andalso TM > 0]);
        false ->
            io:format("sysmem_total_positive=false~n")
    end,
    case lists:keyfind(free_memory, 1, SysMem) of
        {free_memory, FM} ->
            io:format("sysmem_free_nonneg=~p~n",
                      [is_integer(FM) andalso FM >= 0]);
        false ->
            io:format("sysmem_free_nonneg=false~n")
    end,
    %% system_total_memory repeats total_memory on Linux.
    case {lists:keyfind(total_memory, 1, SysMem),
          lists:keyfind(system_total_memory, 1, SysMem)} of
        {{total_memory, TM2}, {system_total_memory, STM}} ->
            io:format("sysmem_system_total_eq_total=~p~n", [TM2 =:= STM]);
        _ ->
            io:format("sysmem_system_total_eq_total=false~n")
    end,

    %% memsup:get_os_wordsize/0 -- 32 | 64.
    WS = memsup:get_os_wordsize(),
    io:format("wordsize_32_or_64=~p~n", [WS =:= 32 orelse WS =:= 64]),

    %% memsup:get_check_interval/0 -- 60_000 (default 1-minute interval).
    CI = memsup:get_check_interval(),
    io:format("check_interval_is_int=~p~n", [is_integer(CI)]),
    io:format("check_interval_eq_60000=~p~n", [CI =:= 60000]),

    %% memsup watermarks and helper timeout.
    SW = memsup:get_sysmem_high_watermark(),
    io:format("sysmem_watermark_is_int=~p~n", [is_integer(SW)]),
    PW = memsup:get_procmem_high_watermark(),
    io:format("procmem_watermark_is_int=~p~n", [is_integer(PW)]),
    HT = memsup:get_helper_timeout(),
    io:format("helper_timeout_is_int=~p~n", [is_integer(HT)]),

    %% disksup:get_disk_data/0 -- [{Id::string(), KiBTotal, Capacity%}].
    DiskData = disksup:get_disk_data(),
    io:format("disk_data_is_list=~p~n", [is_list(DiskData)]),
    io:format("disk_data_nonempty=~p~n", [length(DiskData) > 0]),
    DiskOk = lists:all(
                 fun({Id, KiB, Cap}) ->
                     is_list(Id) andalso is_integer(KiB) andalso
                     is_integer(Cap) andalso Cap >= 0 andalso Cap =< 100;
                    (_) -> false
                 end,
                 DiskData),
    io:format("disk_data_shape_ok=~p~n", [DiskOk]),
    HasRoot = lists:any(fun({Id, _, _}) -> Id =:= "/" end, DiskData),
    io:format("disk_data_has_root=~p~n", [HasRoot]),

    %% disksup:get_disk_info/0 -- [{Id, KiBTotal, KiBAvail, Capacity%}] (OTP 26+).
    DiskInfo = disksup:get_disk_info(),
    io:format("disk_info_is_list=~p~n", [is_list(DiskInfo)]),
    io:format("disk_info_nonempty=~p~n", [length(DiskInfo) > 0]),
    DiskInfoOk = lists:all(
                     fun({Id, KiB, KibAvail, Cap}) ->
                         is_list(Id) andalso is_integer(KiB) andalso
                         is_integer(KibAvail) andalso is_integer(Cap) andalso
                         Cap >= 0 andalso Cap =< 100 andalso KibAvail =< KiB;
                        (_) -> false
                     end,
                     DiskInfo),
    io:format("disk_info_shape_ok=~p~n", [DiskInfoOk]),

    %% disksup:get_disk_info/1 on "/" -- single-entry list.
    PathStr = "/",
    RootInfo = disksup:get_disk_info(PathStr),
    io:format("disk_info_1_is_list=~p~n", [is_list(RootInfo)]),
    io:format("disk_info_1_nonempty=~p~n", [length(RootInfo) > 0]),

    %% disksup config getters.
    DCI = disksup:get_check_interval(),
    io:format("disk_check_interval_is_int=~p~n", [is_integer(DCI)]),
    io:format("disk_check_interval_eq_1800000=~p~n", [DCI =:= 1800000]),
    AFT = disksup:get_almost_full_threshold(),
    io:format("almost_full_threshold_eq_80=~p~n", [AFT =:= 80]),

    %% cpu_sup load averages -- non-negative integers (sunify-scaled).
    A1 = cpu_sup:avg1(),
    io:format("avg1_is_nonneg_int=~p~n", [is_integer(A1) andalso A1 >= 0]),
    A5 = cpu_sup:avg5(),
    io:format("avg5_is_nonneg_int=~p~n", [is_integer(A5) andalso A5 >= 0]),
    A15 = cpu_sup:avg15(),
    io:format("avg15_is_nonneg_int=~p~n", [is_integer(A15) andalso A15 >= 0]),

    %% cpu_sup:nprocs/0 -- total process count from /proc/loadavg denominator.
    NP = cpu_sup:nprocs(),
    io:format("nprocs_is_pos_int=~p~n", [is_integer(NP) andalso NP > 0]),

    %% cpu_sup:util/0 -- number (float) in 0..100.
    %% Call twice so the second call computes a delta.
    _ = cpu_sup:util(),
    timer:sleep(50),
    U = cpu_sup:util(),
    io:format("util_0_is_number=~p~n", [is_number(U)]),
    io:format("util_0_in_range=~p~n", [U >= 0.0 andalso U =< 100.0]),

    %% cpu_sup:util([]) -- {all, Busy::float(), NonBusy::float(), []}.
    _ = cpu_sup:util([]),
    timer:sleep(50),
    case cpu_sup:util([]) of
        {all, Busy, NonBusy, []} ->
            io:format("util_1_bare_tag_all=true~n"),
            io:format("util_1_busy_is_float=~p~n", [is_float(Busy)]),
            io:format("util_1_nonbusy_is_float=~p~n", [is_float(NonBusy)]),
            Pct = Busy + NonBusy,
            io:format("util_1_sums_to_100=~p~n",
                      [abs(Pct - 100.0) < 0.5]);
        Other ->
            io:format("util_1_bare_tag_all=~p~n", [Other]),
            io:format("util_1_busy_is_float=bad~n"),
            io:format("util_1_nonbusy_is_float=bad~n"),
            io:format("util_1_sums_to_100=bad~n")
    end,

    %% cpu_sup:util([detailed]) -- {[CPUIDs], [{State, Pct}], [{State, Pct}], []}.
    _ = cpu_sup:util([detailed]),
    timer:sleep(50),
    case cpu_sup:util([detailed]) of
        {CPUIDs, BusyD, NonBusyD, []} ->
            io:format("util_detailed_cpuids_is_list=~p~n", [is_list(CPUIDs)]),
            io:format("util_detailed_busy_is_list=~p~n", [is_list(BusyD)]),
            io:format("util_detailed_nonbusy_is_list=~p~n",
                      [is_list(NonBusyD)]),
            io:format("util_detailed_busy_nonempty=~p~n",
                      [length(BusyD) > 0]),
            BusyPairs = lists:all(
                            fun({S, V}) -> is_atom(S) andalso is_float(V);
                               (_) -> false
                            end, BusyD),
            io:format("util_detailed_busy_pairs_ok=~p~n", [BusyPairs]);
        Other2 ->
            io:format("util_detailed_cpuids_is_list=~p~n", [Other2]),
            io:format("util_detailed_busy_is_list=bad~n"),
            io:format("util_detailed_nonbusy_is_list=bad~n"),
            io:format("util_detailed_busy_nonempty=bad~n"),
            io:format("util_detailed_busy_pairs_ok=bad~n")
    end,

    %% cpu_sup:util([per_cpu]) -- [{CPUId::int(), Busy::float(), NonBusy::float(), []}].
    _ = cpu_sup:util([per_cpu]),
    timer:sleep(50),
    PerCpu = cpu_sup:util([per_cpu]),
    io:format("util_per_cpu_is_list=~p~n", [is_list(PerCpu)]),
    io:format("util_per_cpu_nonempty=~p~n", [length(PerCpu) > 0]),
    PerCpuOk = lists:all(
                   fun({Id, B, NB, []}) ->
                       is_integer(Id) andalso is_float(B) andalso is_float(NB);
                      (_) -> false
                   end,
                   PerCpu),
    io:format("util_per_cpu_shapes_ok=~p~n", [PerCpuOk]),

    %% Back-to-back calls: a CPU whose counters did not move is charged one
    %% user tick, so every CPU's busy and non-busy shares still add up to 100.
    _ = cpu_sup:util([per_cpu]),
    Again = cpu_sup:util([per_cpu]),
    io:format("util_per_cpu_back_to_back_sums_to_100=~p~n",
              [lists:all(fun({_, B2, NB2, []}) -> abs(B2 + NB2 - 100) < 1.0e-6 end,
                         Again)]),

    %% Stop os_mon cleanly.
    ok = application:stop(os_mon),
    io:format("os_mon_stopped=true~n"),
    halt(0).
"#;

/// DREAM's os_mon application + memsup/disksup/cpu_sup data surface matches
/// The pinned OTP on all structural predicates when os_mon is started.
///
/// The one known documented deviation -- `memsup:get_memory_data/0` Worst
/// field -- is NOT compared: OTP returns `{WorstPid, Bytes}` from a live
/// process scan; DREAM returns `undefined` (the system-only shape). All other
/// shapes, types, key sets, and plausibility invariants are compared.
#[test]
fn dream_os_mon_application_and_apis_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: os_mon application sweep requires mise-pinned OTP");
        return;
    };
    let script = write_escript("os-mon-app", OS_MON_APPLICATION_PROBE);
    let otp_out = run_escript_simple(&support::tool_bin(&otp_root, "escript"), &[], &script);
    let dream_out = run_escript_simple(&support::dream_bin(), &["escript"], &script);

    for key in &[
        "os_mon_started=",
        "mem_data_arity=",
        "mem_total_is_int=",
        "mem_alloc_is_int=",
        "mem_total_positive=",
        "mem_alloc_nonneg=",
        "mem_alloc_le_total=",
        "sysmem_is_list=",
        "sysmem_nonempty=",
        "sysmem_has_required_keys=",
        "sysmem_total_positive=",
        "sysmem_free_nonneg=",
        "sysmem_system_total_eq_total=",
        "wordsize_32_or_64=",
        "check_interval_is_int=",
        "check_interval_eq_60000=",
        "sysmem_watermark_is_int=",
        "procmem_watermark_is_int=",
        "helper_timeout_is_int=",
        "disk_data_is_list=",
        "disk_data_nonempty=",
        "disk_data_shape_ok=",
        "disk_data_has_root=",
        "disk_info_is_list=",
        "disk_info_nonempty=",
        "disk_info_shape_ok=",
        "disk_info_1_is_list=",
        "disk_info_1_nonempty=",
        "disk_check_interval_is_int=",
        "disk_check_interval_eq_1800000=",
        "almost_full_threshold_eq_80=",
        "avg1_is_nonneg_int=",
        "avg5_is_nonneg_int=",
        "avg15_is_nonneg_int=",
        "nprocs_is_pos_int=",
        "util_0_is_number=",
        "util_0_in_range=",
        "util_1_bare_tag_all=",
        "util_1_busy_is_float=",
        "util_1_nonbusy_is_float=",
        "util_1_sums_to_100=",
        "util_detailed_cpuids_is_list=",
        "util_detailed_busy_is_list=",
        "util_detailed_nonbusy_is_list=",
        "util_detailed_busy_nonempty=",
        "util_detailed_busy_pairs_ok=",
        "util_per_cpu_is_list=",
        "util_per_cpu_nonempty=",
        "util_per_cpu_shapes_ok=",
        "util_per_cpu_back_to_back_sums_to_100=",
        "os_mon_stopped=",
    ] {
        let otp_val = line_value(&otp_out, key);
        let dream_val = line_value(&dream_out, key);
        assert_eq!(
            otp_val, dream_val,
            "os_mon divergence on {key}\n\
             otp:\n{otp_out}\n\
             dream:\n{dream_out}"
        );
    }
}

// ---------------------------------------------------------------------------
// etop text report structure + column headers + sort ordering
// ---------------------------------------------------------------------------

/// DREAM's `etop` text report reaches the output (at least one header and
/// one data report), carries the required column headers, and produces
/// entries sorted descending by the chosen sort key.
///
/// The exact column widths vary because etop adjusts them to the console
/// width; we assert the column NAMES are present in the header line.
/// Sort ordering is verified structurally: every adjacent pair of Reds/Memory
/// values must be nonincreasing for the corresponding sort key.
///
/// This extends the existing `etop_text_report_reaches_output_like_otp`
/// test (which only checks the presence of "nonode@nohost" + "Load:") by
/// also asserting the column structure and sort-key ordering.
#[test]
fn dream_etop_text_columns_and_sort_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: etop sort test requires mise-pinned OTP");
        return;
    };

    // sort=memory: run on OTP and DREAM, require one complete report, and
    // verify every adjacent pair in the requested column.
    let mem_script_body = "#!/usr/bin/env escript\n\
        %%! -noshell\n\
        main(_) ->\n\
        \x20   etop:start([{output, text}, {interval, 1}, {lines, 5}, \
            {sort, memory}]),\n\
        \x20   timer:sleep(2000),\n\
        \x20   halt(0).\n";
    let mem_script = write_escript("etop-mem", mem_script_body);

    let mut otp_mem_cmd = Command::new(support::tool_bin(&otp_root, "escript"));
    otp_mem_cmd.arg(&mem_script);
    let otp_mem = run_until_complete_report(otp_mem_cmd, Duration::from_secs(10));
    check_etop_output("OTP sort=memory", &otp_mem, "Memory");

    let mut dream_mem_cmd = Command::new(support::dream_bin());
    dream_mem_cmd
        .arg("escript")
        .arg(&mem_script)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        // K-A chunk 6: pin to one scheduler (count-sensitive etop probe).
        .env("DREAMVM_SCHEDULERS", "1");
    // DREAM's etop:start/{1,2} currently BLOCKS (a runtime divergence from
    // OTP, which returns after spawning the periodic-output process); the
    // escript never reaches timer:sleep/halt, so the runner must kill it.
    // Stop only after the first report's closing rule is visible. A second
    // node-header marker was merely a cadence proxy and could wait forever
    // after a complete first report.
    let dream_mem = run_until_complete_report(dream_mem_cmd, Duration::from_secs(60));
    check_etop_output("DREAM sort=memory", &dream_mem, "Memory");

    // sort=reductions: DREAM must produce valid output.
    let reds_script_body = "#!/usr/bin/env escript\n\
        %%! -noshell\n\
        main(_) ->\n\
        \x20   etop:start([{output, text}, {interval, 1}, {lines, 5}, \
            {sort, reductions}]),\n\
        \x20   timer:sleep(2000),\n\
        \x20   halt(0).\n";
    let reds_script = write_escript("etop-reds", reds_script_body);

    let mut dream_reds_cmd = Command::new(support::dream_bin());
    dream_reds_cmd
        .arg("escript")
        .arg(&reds_script)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        // K-A chunk 6: pin to one scheduler (count-sensitive etop probe).
        .env("DREAMVM_SCHEDULERS", "1");
    let dream_reds = run_until_complete_report(dream_reds_cmd, Duration::from_secs(60));
    check_etop_output("DREAM sort=reductions", &dream_reds, "Reds");
}

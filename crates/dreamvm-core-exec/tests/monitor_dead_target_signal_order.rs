//! Differential: a monitor on an already-dead process answers with `noproc`
//! *after* every signal that process sent the monitoring process before it
//! exited.
//!
//! The pinned OTP's reference manual ("Signals", `ref_man_processes.md`) gives
//! the only ordering guarantee: signals from one entity to another arrive in
//! send order. A `monitor` signal that finds no process is answered by a
//! `down` signal from that process identifier (ERTS `monitor/2` in
//! `erts/emulator/beam/bif.c` queues it with
//! `erts_proc_sig_send_monitor_down(NULL, Id, ...)`), so it cannot overtake a
//! message the process sent while it was alive. `file_io_server:do_start/4`
//! relies on this: its child sends `{Ref, {error, Reason}}` and exits before
//! the parent's `monitor/2`, and the parent must take the error message rather
//! than `{'DOWN', _, _, _, noproc}`.
//!
//! The race only exists with parallel schedulers, so the probe repeats it on a
//! four-thread pool and counts both the rounds that met a dead target and the
//! rounds whose `DOWN` overtook the earlier message.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_panics_doc)]

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::MultiSchedulerPool;
use dreamvm_core_word::{AtomTable, RawWord};

const ROUNDS: i64 = 400;

const PROBE_SRC: &str = r#"-module(monitor_dead_order).
-export([run/1]).

%% Returns Overtaken * 10000 + NoprocRounds.
run(Rounds) -> run(Rounds, 0, 0).

run(0, Overtaken, Noproc) ->
    Overtaken * 10000 + Noproc;
run(N, Overtaken, Noproc) ->
    Self = self(),
    Child = spawn(fun() -> Self ! {sent_before_exit, self()} end),
    wait_dead(Child),
    Ref = monitor(process, Child),
    First = receive M1 -> M1 end,
    Second = receive M2 -> M2 end,
    case {First, Second} of
        {{sent_before_exit, Child}, {'DOWN', Ref, process, Child, noproc}} ->
            run(N - 1, Overtaken, Noproc + 1);
        {{sent_before_exit, Child}, {'DOWN', Ref, process, Child, _}} ->
            run(N - 1, Overtaken, Noproc);
        {{'DOWN', Ref, process, Child, _}, {sent_before_exit, Child}} ->
            run(N - 1, Overtaken + 1, Noproc)
    end.

wait_dead(Pid) ->
    case is_process_alive(Pid) of
        true -> wait_dead(Pid);
        false -> ok
    end.
"#;

#[test]
fn monitor_of_dead_process_orders_noproc_after_its_earlier_messages_like_otp() {
    let scratch =
        std::env::temp_dir().join(format!("dreamvm_monitor_dead_order_{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let src = scratch.join("monitor_dead_order.erl");
    std::fs::write(&src, PROBE_SRC).unwrap();

    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let erl = otp.executable("erl").expect("erl executable");
    let status = Command::new(erlc)
        .args(["-o", scratch.to_str().unwrap(), src.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(status.success(), "erlc must compile monitor_dead_order.erl");

    let eval = format!("io:format(\"ORACLE: ~w~n\", [monitor_dead_order:run({ROUNDS})]), halt(0).");
    let otp_out = Command::new(erl)
        .args(["-noshell", "-pa", scratch.to_str().unwrap(), "-eval", &eval])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(otp_out.status.success(), "OTP oracle failed: {otp_out:?}");
    let oracle: i64 = String::from_utf8(otp_out.stdout)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("ORACLE: "))
        .expect("missing ORACLE: line")
        .trim()
        .parse()
        .unwrap();
    assert_eq!(oracle / 10000, 0, "OTP never lets DOWN overtake: {oracle}");
    assert!(oracle % 10000 > 0, "OTP oracle must meet dead targets");

    let beam = std::fs::read(scratch.join("monitor_dead_order.beam")).unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&beam, &atoms).unwrap());
    let cs = Arc::new(cs);

    let mut pool = MultiSchedulerPool::new(4, cs, atoms, 32);
    let probe = pool.spawn_beam_mfa(
        "monitor_dead_order",
        "run",
        &[DetachedTerm::immediate(RawWord::small(ROUNDS))],
    );
    assert!(
        pool.wait_until_idle(Duration::from_secs(20)),
        "pool must finish {ROUNDS} monitor rounds"
    );
    let record = pool.completed_record(probe).expect("probe must complete");
    let result = match record.normal_return {
        Some(DetachedTerm::Immediate(w)) => w.as_small().unwrap(),
        other => panic!(
            "probe failed: normal={other:?}, exit_reason={:?}",
            record.exit_reason
        ),
    };
    pool.clear_completed_records();
    pool.shutdown_and_join();
    let _ = std::fs::remove_dir_all(&scratch);

    let (overtaken, noproc) = (result / 10000, result % 10000);
    assert!(noproc > 0, "no round monitored an already-dead process");
    assert_eq!(
        overtaken, 0,
        "{overtaken} of {ROUNDS} noproc DOWNs overtook a message the dead \
         process sent first ({noproc} rounds met a dead target)"
    );
}

const ALIAS_PARITY_SRC: &str = r#"-module(alias_demonitor_parity).
-export([run/0, check_reply_demonitor_prio_cleanup/0]).
-record #demo_rec{m = #{}, k = 0}.

drain_msg(Tag) ->
    receive
        {Tag, V} -> {got, V}
    after 0 ->
        empty
    end.

find_error_info([]) -> no_error_info;
find_error_info([{error_info, Map} | _]) ->
    case Map of
        #{cause := Cause} -> Cause;
        _ -> no_cause
    end;
find_error_info([_ | Rest]) -> find_error_info(Rest).

run() ->
    %% 1. Plain alias() must survive demonitor/1 and demonitor/2 ([flush]).
    A = alias(),
    true = demonitor(A),
    true = demonitor(A, [flush]),
    A ! {t1, alive},
    R1 = drain_msg(t1),
    true = unalias(A),
    A ! {t1, dead},
    R1b = drain_msg(t1),

    %% 2. {alias, explicit_unalias} on live pid must survive demonitor/1,2 until unalias/1.
    Live = spawn(fun() -> receive stop -> ok end end),
    M1 = monitor(process, Live, [{alias, explicit_unalias}]),
    true = demonitor(M1, [flush]),
    M1 ! {t2, still_active},
    R2 = drain_msg(t2),
    true = unalias(M1),
    M1 ! {t2, gone},
    R2b = drain_msg(t2),
    Live ! stop,

    %% 3. {alias, explicit_unalias} on exiting pid must survive BOTH 'DOWN' and subsequent demonitor!
    Short = spawn(fun() -> ok end),
    M2 = monitor(process, Short, [{alias, explicit_unalias}]),
    receive {'DOWN', M2, process, Short, _} -> ok end,
    M2 ! {t3, after_down},
    R3a = drain_msg(t3),
    true = demonitor(M2, [flush]),
    M2 ! {t3, after_demon},
    R3b = drain_msg(t3),
    true = unalias(M2),
    M2 ! {t3, after_unalias},
    R3c = drain_msg(t3),

    %% 4. {alias, explicit_unalias} vs {alias, demonitor} on unregistered name (noproc).
    M4 = monitor(process, unregistered_target_xyz_99, [{alias, explicit_unalias}]),
    receive {'DOWN', M4, process, {unregistered_target_xyz_99, _}, noproc} -> ok end,
    M4 ! {t4, noproc_explicit},
    R4a = drain_msg(t4),
    true = unalias(M4),
    M5 = monitor(process, unregistered_target_xyz_99, [{alias, demonitor}]),
    receive {'DOWN', M5, process, {unregistered_target_xyz_99, _}, noproc} -> ok end,
    M5 ! {t5, noproc_demon},
    R4b = drain_msg(t5),

    %% 5. reply_demonitor with [priority, {tag, CustomTag}] auto-deactivates alias & monitor on reply.
    Responder = spawn(fun() ->
        receive
            {ask, Alias} ->
                Alias ! {Alias, pong},
                receive stop -> ok end
        end
    end),
    M6 = monitor(process, Responder, [priority, {alias, reply_demonitor}, {tag, {my_down, [1, 2]}}]),
    PrioBefore = process_info(self(), priority_messages),
    Responder ! {ask, M6},
    ReplyVal = receive {M6, V} -> V end,
    M6 ! {t6, dropped_after_reply},
    R6 = drain_msg(t6),
    UnaliasAfterReply = unalias(M6),
    Responder ! stop,
    NoDownAfterReply = receive
        {my_down, _} -> unexpected_custom_down;
        {'DOWN', M6, _, _, _} -> unexpected_down
    after 10 ->
        no_down
    end,

    %% 6. BIF_CALL_META isolation across guard BIF failure -> non-registry binary_to_term/1 failure!
    GuardRes = if map_get(missing, #{}) =:= 1 -> bad; true -> ok end,
    B2tCause = try erlang:binary_to_term(<<131, 255>>) of
        _ -> none
    catch
        error:badarg:Stk ->
            case Stk of
                [{erlang, binary_to_term, _, Info} | _] -> find_error_info(Info);
                _ -> other_stk
            end
    end,

    %% 7. maps:from_list/1 & erts_internal:map_next/3 deduplicating distinct allocations of
    %%    external PIDs and OTP 29 native records containing nested reversed-atom maps!
    Zz = erlang:binary_to_atom(<<"zz_dyn_key">>, utf8),
    Aa = erlang:binary_to_atom(<<"aa_dyn_key">>, utf8),
    ExtPidBin = <<131, 88, 100, 0, 11, "peer@remote", 42:32/big, 0:32/big, 1:32/big>>,
    Ext1 = erlang:binary_to_term(ExtPidBin),
    Ext2 = erlang:binary_to_term(ExtPidBin),
    MapExt = maps:from_list([{Ext1, 10}, {Ext2, 20}]),
    SubM1 = maps:from_list([{Zz, 1}, {Aa, 2}]),
    SubM2 = maps:from_list([{Aa, 2}, {Zz, 1}]),
    Rec1 = #demo_rec{m = SubM1, k = 7},
    Rec2 = #demo_rec{m = SubM2, k = 7},
    MapRec = maps:from_list([{Rec1, 50}, {Rec2, 60}]),
    IterCheck = case erts_internal:map_next(0, MapRec, iterator) of
        {_, VRec, none} -> VRec;
        L when is_list(L) -> length(L)
    end,

    erlang:phash2({
        R1, R1b, R2, R2b, R3a, R3b, R3c, R4a, R4b,
        PrioBefore, ReplyVal, R6, UnaliasAfterReply, NoDownAfterReply,
        GuardRes, B2tCause,
        erlang:map_size(MapExt), erlang:map_get(Ext1, MapExt),
        erlang:map_size(MapRec), IterCheck
    }).

%% Verifies DREAM clears `cold.prio_monitors` and `cold.monitor_tags` when `reply_demonitor` fires
%% (both same-scheduler and cross-scheduler), returning `1` iff `priority_messages` transitions
%% `true -> false` cleanly.
check_reply_demonitor_prio_cleanup() ->
    Responder = spawn(fun() ->
        receive
            {ask, Alias} -> Alias ! {Alias, pong}
        end
    end),
    M = monitor(process, Responder, [priority, {alias, reply_demonitor}, {tag, {my_down, [1, 2, 3]}}]),
    {priority_messages, true} = process_info(self(), priority_messages),
    Responder ! {ask, M},
    pong = receive {M, V} -> V end,
    {priority_messages, false} = process_info(self(), priority_messages),
    1.
"#;

#[test]
fn alias_demonitor_explicit_unalias_priority_cleanup_and_map_dedup_match_otp29() {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let scratch = std::env::temp_dir().join(format!("dreamvm_alias_parity_{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let src = scratch.join("alias_demonitor_parity.erl");
    std::fs::write(&src, ALIAS_PARITY_SRC).unwrap();

    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let erl = otp.executable("erl").expect("erl executable");
    let status = Command::new(erlc)
        .args(["-o", scratch.to_str().unwrap(), src.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(
        status.success(),
        "erlc must compile alias_demonitor_parity.erl"
    );

    let otp_out = Command::new(erl)
        .args([
            "-noshell",
            "-pa",
            scratch.to_str().unwrap(),
            "-eval",
            "io:format(\"HASH: ~w~n\", [alias_demonitor_parity:run()]), halt(0).",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(otp_out.status.success(), "OTP oracle failed: {otp_out:?}");
    let expected_hash: i64 = String::from_utf8(otp_out.stdout)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("HASH: "))
        .expect("missing HASH: line")
        .trim()
        .parse()
        .unwrap();

    let beam = std::fs::read(scratch.join("alias_demonitor_parity.beam")).unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&beam, &atoms).unwrap());
    let cs = Arc::new(cs);

    let mut pool = MultiSchedulerPool::new(2, cs, atoms, 32);
    let probe = pool.spawn_beam_mfa("alias_demonitor_parity", "run", &[]);
    assert!(
        pool.wait_until_idle(Duration::from_secs(15)),
        "alias_demonitor_parity must complete"
    );
    let record = pool.completed_record(probe).expect("probe must complete");
    let got_hash = match record.normal_return {
        Some(DetachedTerm::Immediate(w)) => w.as_small().unwrap(),
        other => panic!(
            "alias_demonitor_parity failed: normal={other:?}, exit_reason={:?}",
            record.exit_reason
        ),
    };
    let prio_probe = pool.spawn_beam_mfa(
        "alias_demonitor_parity",
        "check_reply_demonitor_prio_cleanup",
        &[],
    );
    assert!(
        pool.wait_until_idle(Duration::from_secs(5)),
        "check_reply_demonitor_prio_cleanup must complete"
    );
    let prio_rec = pool
        .completed_record(prio_probe)
        .expect("prio_probe must complete");
    assert!(
        matches!(
            prio_rec.normal_return,
            Some(DetachedTerm::Immediate(w)) if w == RawWord::small(1)
        ),
        "reply_demonitor must clear prio_monitors & monitor_tags: {prio_rec:?}"
    );

    pool.clear_completed_records();
    pool.shutdown_and_join();
    let _ = std::fs::remove_dir_all(&scratch);

    assert_eq!(got_hash, expected_hash);
}

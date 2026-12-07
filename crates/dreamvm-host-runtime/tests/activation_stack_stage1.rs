//! Stage 1 verification suite for the unified cross-language `ActivationStack`,
//! demand-driven `RecvDemand` mailboxes, shard-owned `CallWait` routing,
//! activation-scoped `WakeActivation` timers, OTP 29.1.2 `erlang:hibernate/3`,
//! settle-and-rebase `call_memory` profiling, and `erl_debugger` interleaved frames.

#![forbid(unsafe_code)]
#![cfg(all(feature = "beam-std", feature = "fiber", feature = "tokio"))]

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_core_actor::{
    AsyncFunOutcome, AsyncFutureHome, CallDeadline, DetachedTerm, SignalEnvelope,
    TIMER_KIND_CALL_DEADLINE,
};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::cold_resources::{
    NativeCallableObj, NativeCallableResult, SharedColdResourceTable, cold_handle_header,
};
use dreamvm_core_word::{
    ATOM_OK, AtomTable, CLOSURE_FLAG_NATIVE_FUN, RawWord, SPACE_YOUNG, TAG_BOXED,
};
use dreamvm_host_runtime::{
    CallbackCtx, CallbackError, Delivery, ProcessDest, ProcessSpec, ShutdownOutcome, Vm, VmConfig,
    atom,
};
use dreamvm_nif::{BeamDecode as Decode, BeamEncode as Encode, OwnedTerm, Pid, Request};
use dreamvm_test_toolchain::output_bounded;
use erly_symbols::Atom;

const PROBE_ERL: &str = r#"-module(stage1_probe).
-export([
    selective_recv_around_async/1,
    double_on_same_pid/1,
    sleep_beam/1,
    legacy_pid_reply_server/0,
    otp_alias_reply_server/0,
    hib_probe_otp_shapes/0,
    hib_wake_target/2,
    hib3_inside_apply/1,
    hib0_inside_apply/1,
    outer_profiled_call/2,
    child_profiled_alloc/1,
    outer_debugger_frame/2,
    inner_debugger_park/2,
    inner_raise_deep/1,
    outer_catch_rethrow/2,
    outer_with_catch_park/2,
    tail_call_into_fun/2
]).

%% Selective receive matches `{trigger, Fun}`, runs `Fun(10)` BEFORE removing any
%% earlier messages (`m1`, `m2`), then drains all remaining mailbox messages in FIFO order.
selective_recv_around_async(SyncCaller) ->
    SyncCaller ! {ready_for_mail, self()},
    receive
        {trigger, Fun} ->
            Computed = Fun(10),
            {Computed, drain_all()}
    after 5000 ->
        timeout_waiting_trigger
    end.

drain_all() ->
    receive
        Msg -> [Msg | drain_all()]
    after 20 ->
        []
    end.

double_on_same_pid(X) ->
    {self(), X * 2}.

sleep_beam(Ms) ->
    receive
    after Ms ->
        beam_slept_full
    end.

%% Replies via OTP 24+ `[alias | Ref]` (`Alias ! {Tag, Reply}`).
otp_alias_reply_server() ->
    receive
        {'$gen_call', {_Caller, [alias | Alias] = Tag}, {calc, N}} ->
            Alias ! {Tag, N + 100},
            otp_alias_reply_server();
        stop ->
            ok
    end.

%% Legacy responder: extracts `Ref` from `[alias | Ref]` (or bare `Ref`) and sends
%% `{Ref, Reply}` directly to `CallerPid` (`SignalEnvelope::Message`), NOT via `AliasReply`!
legacy_pid_reply_server() ->
    receive
        {'$gen_call', {CallerPid, [alias | Ref]}, {calc, N}} ->
            CallerPid ! {Ref, N + 200},
            legacy_pid_reply_server();
        {'$gen_call', {CallerPid, Ref}, {calc, N}} when is_reference(Ref) ->
            CallerPid ! {Ref, N + 200},
            legacy_pid_reply_server();
        stop ->
            ok
    end.

make_improper_len(0, Tail) -> Tail;
make_improper_len(N, Tail) -> [N | make_improper_len(N - 1, Tail)].

hib_wake_target(ReportTo, Sum) ->
    ReportTo ! {hib_woke, Sum}.

%% Returns a deterministic tuple of outcomes for differential comparison with OTP 29.1.2.
hib_probe_otp_shapes() ->
    %% 1. Non-atom M or F -> `badarg`
    R_BadM = try erlang:hibernate(123, f, []) catch C1:E1 -> {C1, E1} end,
    R_BadF = try erlang:hibernate(?MODULE, 456, []) catch C2:E2 -> {C2, E2} end,
    %% 2. `< 256` improper list -> `badarg`
    R_ImpShort = try erlang:hibernate(?MODULE, f, make_improper_len(5, bad_tail))
                 catch C3:E3 -> {C3, E3} end,
    %% 3. `256` cons cells ending in improper tail -> `system_limit` (OTP MAX_ARG=256 walk)
    R_Imp256 = try erlang:hibernate(?MODULE, f, make_improper_len(256, bad_tail))
               catch C4:E4 -> {C4, E4} end,
    %% 4. `257` proper list -> `system_limit`
    R_Prop257 = try erlang:hibernate(?MODULE, f, lists:seq(1, 257))
                catch C5:E5 -> {C5, E5} end,
    %% 5. `256` proper list on a nonexistent module -> sleeps WITHOUT pre-sleep autoload,
    %%    and only raises `undef` after a message wakes it!
    {Pid256, Mon256} = spawn_monitor(fun() ->
        erlang:hibernate(nonexistent_mod_never_loaded_stage1, nope, lists:seq(1, 256))
    end),
    ok = wait_until_hibernated(Pid256, 200),
    {current_function, CF256} = erlang:process_info(Pid256, current_function),
    Pid256 ! wake_now,
    Down256 = receive
        {'DOWN', Mon256, process, Pid256, Reason} ->
            case Reason of
                {undef, [{nonexistent_mod_never_loaded_stage1, nope, Args, _} | _]}
                    when is_list(Args), length(Args) =:= 256 ->
                    undef_256_verified;
                Other ->
                    {unexpected_down, Other}
            end
    after 3000 ->
        down_timeout
    end,
    {R_BadM, R_BadF, R_ImpShort, R_Imp256, R_Prop257, CF256, Down256}.

wait_until_hibernated(_Pid, 0) -> erlang:error(not_hibernated);
wait_until_hibernated(Pid, Tries) ->
    case erlang:process_info(Pid, current_function) of
        {current_function, {erlang, hibernate, 3}} -> ok;
        _ ->
            erlang:yield(),
            timer:sleep(2),
            wait_until_hibernated(Pid, Tries - 1)
    end.

hib3_inside_apply(ReportTo) ->
    erlang:hibernate(?MODULE, hib_wake_target, [ReportTo, 909]).

hib0_inside_apply(NotifyParent) ->
    NotifyParent ! {hib0_sleeping, self()},
    erlang:hibernate(),
    receive
        {resume_val, V} -> V * 3
    after 3000 ->
        -1
    end.

outer_profiled_call(AsyncFun, N) ->
    SmallBox = {outer_only, N},
    ChildRes = AsyncFun(N),
    {SmallBox, ChildRes}.

child_profiled_alloc(N) ->
    lists:seq(1, N).

outer_debugger_frame(AsyncFun, NotifyPid) ->
    Res = AsyncFun(NotifyPid),
    {outer_wrapped, Res}.

inner_debugger_park(NotifyPid, Tag) ->
    NotifyPid ! {parked_inner, self(), Tag},
    receive
        release_inner -> {inner_done, Tag}
    end.

inner_raise_deep(Tag) ->
    inner_raise_leaf(Tag).

inner_raise_leaf(Tag) ->
    erlang:error({deep_leaf_boom, Tag}).

outer_catch_rethrow(AsyncFun, Tag) ->
    try
        AsyncFun(Tag)
    catch
        error:{deep_leaf_boom, Tag}:Stack ->
            [ {M, F} || {M, F, _A, _Info} <- Stack ]
    end.

outer_with_catch_park(AsyncFun, NotifyPid) ->
    try
        AsyncFun(NotifyPid)
    catch
        throw:never_thrown -> impossible
    end.

tail_call_into_fun(AsyncFun, NotifyPid) ->
    AsyncFun(NotifyPid).
"#;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Calc {
    n: i64,
}

fn compile_probe(otp: &dreamvm_test_toolchain::OtpInstallation, dir: &std::path::Path) -> Vec<u8> {
    let erl_path = dir.join("stage1_probe.erl");
    std::fs::write(&erl_path, PROBE_ERL).expect("write stage1_probe.erl");
    let out = output_bounded(
        Command::new(otp.executable("erlc").expect("erlc"))
            .arg("-o")
            .arg(dir)
            .arg(&erl_path)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .stdin(Stdio::null()),
        Duration::from_secs(10),
    );
    assert!(out.status.success(), "erlc failed: {out:?}");
    std::fs::read(dir.join("stage1_probe.beam")).expect("read stage1_probe.beam")
}

#[tokio::test]
async fn recv_demand_call_waits_wake_isolation_hibernate_profiling_and_debugger_work() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = tempfile::tempdir().expect("tempdir");
    let beam_bytes = compile_probe(&otp, tmp.path());

    // ------------------------------------------------------------------------
    // 1. Differential OTP 29.1.2 `erlang:hibernate/3` contract (`<= 256`, `257`,
    //    improper tails, non-atom M/F, no pre-sleep autoload).
    // ------------------------------------------------------------------------
    let otp_eval = output_bounded(
        Command::new(otp.executable("erl").expect("erl"))
            .args([
                "-noshell",
                "-kernel",
                "logger_level",
                "none",
                "-pa",
                tmp.path().to_str().unwrap(),
                "-eval",
                "io:format(\"~0p\", [stage1_probe:hib_probe_otp_shapes()]), halt().",
            ])
            .env("ERL_CRASH_DUMP", "/dev/null")
            .stdin(Stdio::null()),
        Duration::from_secs(10),
    );
    assert!(otp_eval.status.success(), "OTP erl failed: {otp_eval:?}");
    let otp_shapes = String::from_utf8_lossy(&otp_eval.stdout).into_owned();

    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(beam_bytes.clone()),
    )
    .await
    .expect("VM boots");
    let node = vm.node();
    let timeout = Duration::from_secs(5);

    let dream_shapes: String = node
        .with_process(async |proc| {
            let raw: OwnedTerm = proc
                .apply("stage1_probe", "hib_probe_otp_shapes", &[] as &[i64])
                .await
                .expect("hib_probe_otp_shapes on DREAM");
            let chars: OwnedTerm = proc
                .apply(
                    "io_lib",
                    "format",
                    &[proc.node().encode_term(&"~0p").unwrap(), {
                        proc.node().encode_term(&vec![raw]).unwrap()
                    }],
                )
                .await
                .expect("io_lib:format");
            let bin: dreamvm_nif::Bytes = proc
                .apply("erlang", "iolist_to_binary", &[chars])
                .await
                .expect("iolist_to_binary");
            String::from_utf8(bin.into_vec()).expect("utf8")
        })
        .await
        .expect("with_process hib shapes");
    assert_eq!(dream_shapes, otp_shapes, "hibernate/3 parity with OTP 29");

    // ------------------------------------------------------------------------
    // 2. `RecvDemand` preserves caller `Actor::mailbox` & `save_cursor` when
    //    `Node::fun_async` parks in `WaitingNative` without calling `recv()`.
    // ------------------------------------------------------------------------
    let (sleep_entered_tx, sleep_entered_rx) = tokio::sync::oneshot::channel::<()>();
    let sleep_entered_cell = Arc::new(std::sync::Mutex::new(Some(sleep_entered_tx)));
    let async_fun = node
        .fun_async(move |cx: CallbackCtx, (x,): (i64,)| {
            let cell = Arc::clone(&sleep_entered_cell);
            async move {
                if let Some(tx) = cell.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
                let (same_pid, doubled): (Pid, i64) = cx
                    .apply_caught("stage1_probe", "double_on_same_pid", &[x])
                    .await?;
                assert_eq!(same_pid, cx.pid());
                Ok::<_, CallbackError>(doubled + 5)
            }
        })
        .expect("node.fun_async");

    let recv_order: (i64, Vec<(Atom, i64)>) = node
        .with_process(async |proc| {
            let self_pid = proc.self_pid();
            let node_cl = proc.node().clone();
            let fun_term = node_cl.encode_term(&async_fun).unwrap();
            let worker = tokio::spawn(async move {
                let outcome: OwnedTerm = node_cl
                    .eval(
                        "stage1_probe",
                        "selective_recv_around_async",
                        vec![self_pid],
                        Duration::from_secs(5),
                    )
                    .await
                    .expect("selective_recv_around_async");
                outcome.decode::<(i64, Vec<(Atom, i64)>)>().expect("decode")
            });

            let ready: (Atom, Pid) = match proc.recv::<(Atom, Pid)>().await {
                Some(Delivery::Info(v)) => v,
                other => panic!("expected ready_for_mail, got {other:?}"),
            };
            assert_eq!(ready.0.as_str(), "ready_for_mail");
            let target = ProcessDest::from(ready.1);

            // Queue `[m1, m2]` BEFORE `{trigger, Fun}` so `save_cursor` scans past them!
            proc.send(target.clone(), (atom("m"), 1_i64)).unwrap();
            proc.send(target.clone(), (atom("m"), 2_i64)).unwrap();
            proc.send(target.clone(), (atom("trigger"), fun_term))
                .unwrap();

            // Wait until `async_fun` is parked in `WaitingNative`, then send `m3`!
            sleep_entered_rx.await.expect("async_fun entered sleep");
            proc.send(target, (atom("m"), 3_i64)).unwrap();

            worker.await.expect("join worker")
        })
        .await
        .expect("with_process selective_recv");
    assert_eq!(
        recv_order,
        (25, vec![(atom("m"), 1), (atom("m"), 2), (atom("m"), 3)]),
        "WaitingNative callback must preserve save_cursor and FIFO caller mail"
    );

    // ------------------------------------------------------------------------
    // 3. `CallWait` handles BOTH `[alias | Ref]` (`AliasReply`) AND legacy PID
    //    `{Ref, Reply}` (`Message`) across `Async`, `Fiber`, and `Thread`, while
    //    leaving unsolicited mailbox messages untouched!
    // ------------------------------------------------------------------------
    let (otp_srv, legacy_srv): (Pid, Pid) = node
        .with_process(async |proc| {
            let s1: Pid = proc
                .apply(
                    "erlang",
                    "spawn",
                    &[
                        proc.node().encode_term(&atom("stage1_probe")).unwrap(),
                        proc.node()
                            .encode_term(&atom("otp_alias_reply_server"))
                            .unwrap(),
                        proc.node().encode_term(&Vec::<i64>::new()).unwrap(),
                    ],
                )
                .await
                .unwrap();
            let s2: Pid = proc
                .apply(
                    "erlang",
                    "spawn",
                    &[
                        proc.node().encode_term(&atom("stage1_probe")).unwrap(),
                        proc.node()
                            .encode_term(&atom("legacy_pid_reply_server"))
                            .unwrap(),
                        proc.node().encode_term(&Vec::<i64>::new()).unwrap(),
                    ],
                )
                .await
                .unwrap();
            (s1, s2)
        })
        .await
        .unwrap();

    // 3a. `Async` home:
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<(i64, i64, i64)>();
    let otp_a = otp_srv.clone();
    let leg_a = legacy_srv.clone();
    let _async_caller = node
        .spawn_process(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.send(ProcessDest::from(ctx.self_pid()), 777_i64)
                .unwrap();
            let r1 = ctx
                .call(
                    ProcessDest::from(otp_a),
                    Calc { n: 10 },
                    Duration::from_secs(2),
                )
                .await
                .expect("async alias reply");
            let r2 = ctx
                .call(
                    ProcessDest::from(leg_a),
                    Calc { n: 20 },
                    Duration::from_secs(2),
                )
                .await
                .expect("async legacy pid reply");
            let kept = match ctx.recv::<i64>().await {
                Some(Delivery::Info(v)) => v,
                other => panic!("expected kept 777, got {other:?}"),
            };
            let _ = done_tx.send((r1, r2, kept));
            Ok(())
        }))
        .await
        .unwrap();
    assert_eq!(done_rx.await.unwrap(), (110, 220, 777));

    // 3b. `Fiber` home:
    let (fib_tx, fib_rx) = tokio::sync::oneshot::channel::<(i64, i64, i64)>();
    let otp_f = otp_srv.clone();
    let leg_f = legacy_srv.clone();
    let _fiber_caller = node
        .spawn_process(ProcessSpec::fiber(move |fiber| {
            fiber.send(fiber.self_pid(), 888_i64).unwrap();
            let r1 = fiber
                .call(otp_f, Calc { n: 15 }, Duration::from_secs(2))
                .expect("fiber alias reply");
            let r2 = fiber
                .call(leg_f, Calc { n: 25 }, Duration::from_secs(2))
                .expect("fiber legacy pid reply");
            let kept = match fiber.recv::<i64>() {
                Delivery::Info(v) => v,
                other => panic!("expected kept 888, got {other:?}"),
            };
            let _ = fib_tx.send((r1, r2, kept));
            Ok(())
        }))
        .await
        .unwrap();
    assert_eq!(fib_rx.await.unwrap(), (115, 225, 888));

    // 3c. `Thread` home:
    let (thr_tx, thr_rx) = tokio::sync::oneshot::channel::<(i64, i64, i64)>();
    let otp_t = otp_srv.clone();
    let leg_t = legacy_srv.clone();
    let _thread_caller = node
        .spawn_process(ProcessSpec::thread(move |mut ctx| {
            ctx.send(ProcessDest::from(ctx.self_pid()), 999_i64)
                .unwrap();
            let r1 = ctx
                .call(
                    ProcessDest::from(otp_t),
                    Calc { n: 30 },
                    Duration::from_secs(2),
                )
                .expect("thread alias reply");
            let r2 = ctx
                .call(
                    ProcessDest::from(leg_t),
                    Calc { n: 40 },
                    Duration::from_secs(2),
                )
                .expect("thread legacy pid reply");
            let kept = match ctx.recv::<i64>() {
                Some(Delivery::Info(v)) => v,
                other => panic!("expected kept 999, got {other:?}"),
            };
            let _ = thr_tx.send((r1, r2, kept));
            Ok(())
        }))
        .await
        .unwrap();
    assert_eq!(thr_rx.await.unwrap(), (130, 240, 999));

    node.with_process(async |proc| {
        proc.send(ProcessDest::from(otp_srv), atom("stop")).unwrap();
        proc.send(ProcessDest::from(legacy_srv), atom("stop"))
            .unwrap();
    })
    .await
    .unwrap();

    // ------------------------------------------------------------------------
    // 4. Activation-scoped wakeup (`WakeActivation` on outer `Async` frame MUST
    //    NOT cancel a child BEAM `WaitingTimer`!).
    // ------------------------------------------------------------------------
    let (wake_res_tx, wake_res_rx) = tokio::sync::oneshot::channel::<(Atom, Duration, u64)>();
    let _wake_actor = node
        .spawn_process(ProcessSpec::async_task(move |ctx| async move {
            let (poke_tx, poke_rx) = tokio::sync::oneshot::channel::<u64>();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let _ = poke_tx.send(42);
            });
            let mut poke_rx = Box::pin(poke_rx);
            // Poll `poke_rx` once so our activation's `Waker` is registered before `apply`!
            let _ = futures_poll_once(poke_rx.as_mut()).await;

            let started = Instant::now();
            let child_atom: Atom = ctx
                .apply("stage1_probe", "sleep_beam", &[45_i64])
                .await
                .expect("child sleep_beam");
            let elapsed = started.elapsed();
            let val = poke_rx.await.expect("outer oneshot ready after apply");
            let _ = wake_res_tx.send((child_atom, elapsed, val));
            Ok(())
        }))
        .await
        .unwrap();
    let (child_atom, elapsed, outer_val) = wake_res_rx.await.unwrap();
    assert_eq!(child_atom.as_str(), "beam_slept_full");
    assert!(
        elapsed >= Duration::from_millis(38),
        "outer WakeActivation at 10ms must not cancel child 45ms WaitingTimer (elapsed={elapsed:?})"
    );
    assert_eq!(outer_val, 42);

    // ------------------------------------------------------------------------
    // 5. `hibernate/3` discards `caller_frames` while `hibernate/0` preserves them!
    // ------------------------------------------------------------------------
    // 5a. `hibernate/0` preserves `caller_frames`:
    let hib0_res: i64 = node
        .with_process(async |proc| {
            let obs_pid = proc.self_pid();
            let (res_tx, res_rx) = tokio::sync::oneshot::channel::<i64>();
            let _worker = proc
                .node()
                .spawn_process(ProcessSpec::async_task(move |ctx| async move {
                    let v: i64 = ctx
                        .apply("stage1_probe", "hib0_inside_apply", &[obs_pid])
                        .await
                        .expect("hib0_inside_apply returns to outer Rust frame");
                    let _ = res_tx.send(v);
                    Ok(())
                }))
                .await
                .unwrap();
            let sleeping_pid = match proc.recv::<(Atom, Pid)>().await {
                Some(Delivery::Info((tag, p))) if tag.as_str() == "hib0_sleeping" => p,
                other => panic!("expected hib0_sleeping, got {other:?}"),
            };
            tokio::time::sleep(Duration::from_millis(10)).await;
            proc.send(
                ProcessDest::from(sleeping_pid),
                (atom("resume_val"), 14_i64),
            )
            .unwrap();
            res_rx.await.unwrap()
        })
        .await
        .unwrap();
    assert_eq!(hib0_res, 42, "hibernate/0 must preserve caller_frames");

    // 5b. `hibernate/3` discards `caller_frames` and wakes directly into `hib_wake_target/2`:
    let hib3_woke: i64 = node
        .with_process(async |proc| {
            let obs_pid = proc.self_pid();
            let worker = proc
                .node()
                .spawn_process(ProcessSpec::async_task(move |ctx| async move {
                    let _: Atom = ctx
                        .apply("stage1_probe", "hib3_inside_apply", &[obs_pid])
                        .await
                        .unwrap();
                    Ok(())
                }))
                .await
                .unwrap();
            // Wait until worker enters `erlang:hibernate/3`, then wake it!
            let _: Atom = proc
                .apply("stage1_probe", "hib_probe_otp_shapes", &[] as &[i64])
                .await
                .map(|_: OwnedTerm| atom("ok"))
                .unwrap();
            proc.send(ProcessDest::from(worker.pid()), atom("go"))
                .unwrap();
            match proc.recv::<(Atom, i64)>().await {
                Some(Delivery::Info((tag, sum))) if tag.as_str() == "hib_woke" => sum,
                other => panic!("expected hib_woke, got {other:?}"),
            }
        })
        .await
        .unwrap();
    assert_eq!(hib3_woke, 909);

    // ------------------------------------------------------------------------
    // 6. Settle-and-rebase `call_memory` & `+D` `erl_debugger` interleaved frames!
    // ------------------------------------------------------------------------
    let (outer_words, child_words): (i64, i64) = node
        .with_process(async |proc| {
            let alloc_fun = proc
                .node()
                .fun_async(|cx: CallbackCtx, (n,): (i64,)| async move {
                    let list: Vec<i64> = cx
                        .apply_caught("stage1_probe", "child_profiled_alloc", &[n])
                        .await?;
                    Ok::<_, CallbackError>(list.len() as i64)
                })
                .unwrap();
            let _: i64 = proc
                .apply(
                    "erlang",
                    "trace_pattern",
                    &[
                        proc.node()
                            .encode_term(&(atom("stage1_probe"), atom("_"), atom("_")))
                            .unwrap(),
                        proc.node().encode_term(&true).unwrap(),
                        proc.node().encode_term(&vec![atom("call_memory")]).unwrap(),
                    ],
                )
                .await
                .unwrap();
            let _: i64 = proc
                .apply(
                    "erlang",
                    "trace",
                    &[
                        proc.node().encode_term(&proc.self_pid()).unwrap(),
                        proc.node().encode_term(&true).unwrap(),
                        proc.node().encode_term(&vec![atom("call")]).unwrap(),
                    ],
                )
                .await
                .unwrap();
            let _: OwnedTerm = proc
                .apply(
                    "stage1_probe",
                    "outer_profiled_call",
                    &[
                        proc.node().encode_term(&alloc_fun).unwrap(),
                        proc.node().encode_term(&400_i64).unwrap(),
                    ],
                )
                .await
                .unwrap();
            let _: i64 = proc
                .apply(
                    "erlang",
                    "trace",
                    &[
                        proc.node().encode_term(&proc.self_pid()).unwrap(),
                        proc.node().encode_term(&false).unwrap(),
                        proc.node().encode_term(&vec![atom("call")]).unwrap(),
                    ],
                )
                .await
                .unwrap();
            let outer_info: (Atom, Vec<(Pid, i64, i64)>) = proc
                .apply(
                    "erlang",
                    "trace_info",
                    &[
                        proc.node()
                            .encode_term(&(
                                atom("stage1_probe"),
                                atom("outer_profiled_call"),
                                2_i64,
                            ))
                            .unwrap(),
                        proc.node().encode_term(&atom("call_memory")).unwrap(),
                    ],
                )
                .await
                .unwrap();
            let child_info: (Atom, Vec<(Pid, i64, i64)>) = proc
                .apply(
                    "erlang",
                    "trace_info",
                    &[
                        proc.node()
                            .encode_term(&(
                                atom("stage1_probe"),
                                atom("child_profiled_alloc"),
                                1_i64,
                            ))
                            .unwrap(),
                        proc.node().encode_term(&atom("call_memory")).unwrap(),
                    ],
                )
                .await
                .unwrap();
            let ow: i64 = outer_info.1.iter().map(|e| e.2).sum();
            let cw: i64 = child_info.1.iter().map(|e| e.2).sum();
            (ow, cw)
        })
        .await
        .unwrap();
    assert!(
        child_words >= 800,
        "child_profiled_alloc(400) allocates >= 800 cons words, got {child_words}"
    );
    assert!(
        outer_words < 200,
        "settle-and-rebase must not double-charge child apply words to outer_profiled_call (outer={outer_words}, child={child_words})"
    );

    // `+D` `erl_debugger:stack_frames/2` across `outer_debugger_frame -> fun_async -> inner_debugger_park`:
    type DbgFrameMfa = Option<(Atom, Atom, i64)>;
    let (dbg_frame_ids, dbg_frame_mfas): (Vec<i64>, Vec<DbgFrameMfa>) = node
        .with_process(async |proc| {
            let _: OwnedTerm = proc
                .apply(
                    "erts_debug",
                    "set_internal_state",
                    &[
                        proc.node()
                            .encode_term(&atom("available_internal_state"))
                            .unwrap(),
                        proc.node().encode_term(&true).unwrap(),
                    ],
                )
                .await
                .unwrap();
            let _: OwnedTerm = proc
                .apply(
                    "erts_debug",
                    "set_internal_state",
                    &[
                        proc.node().encode_term(&atom("debugger_support")).unwrap(),
                        proc.node().encode_term(&true).unwrap(),
                    ],
                )
                .await
                .unwrap();
            let dbg_fun = proc
                .node()
                .fun_async(|cx: CallbackCtx, (notify_pid,): (Pid,)| async move {
                    let mfa = erly_symbols::Mfa::new(
                        atom("stage1_probe"),
                        atom("inner_debugger_park"),
                        2,
                    );
                    let res: (Atom, i64) = cx
                        .apply_typed_caught(&mfa, (notify_pid, 77_i64))
                        .await
                        .expect("inner_debugger_park");
                    Ok::<_, CallbackError>(res.1)
                })
                .unwrap();
            let obs_pid = proc.self_pid();
            let node_cl = proc.node().clone();
            let spawned = tokio::spawn(async move {
                node_cl
                    .eval::<_, OwnedTerm>(
                        "stage1_probe",
                        "outer_debugger_frame",
                        vec![
                            node_cl.encode_term(&dbg_fun).unwrap(),
                            node_cl.encode_term(&obs_pid).unwrap(),
                        ],
                        Duration::from_secs(5),
                    )
                    .await
            });
            let parked_pid = match proc.recv::<(Atom, Pid, i64)>().await {
                Some(Delivery::Info((t, p, 77))) if t.as_str() == "parked_inner" => p,
                other => panic!("expected parked_inner, got {other:?}"),
            };
            let _: bool = proc
                .apply(
                    "erlang",
                    "suspend_process",
                    std::slice::from_ref(&parked_pid),
                )
                .await
                .unwrap();
            let raw_frames: Vec<OwnedTerm> = proc
                .apply(
                    "erl_debugger",
                    "stack_frames",
                    &[
                        proc.node().encode_term(&parked_pid).unwrap(),
                        proc.node().encode_term(&64_i64).unwrap(),
                    ],
                )
                .await
                .expect("erl_debugger:stack_frames");
            let mut ids = Vec::new();
            let mut mfas = Vec::new();
            for t in &raw_frames {
                let (id, info, _): (i64, OwnedTerm, OwnedTerm) =
                    t.decode().expect("3-tuple debugger frame");
                ids.push(id);
                let mfa = info
                    .decode::<std::collections::BTreeMap<Atom, OwnedTerm>>()
                    .ok()
                    .and_then(|m| m.get(&atom("function"))?.decode::<(Atom, Atom, i64)>().ok());
                mfas.push(mfa);
            }
            let _: bool = proc
                .apply(
                    "erlang",
                    "resume_process",
                    std::slice::from_ref(&parked_pid),
                )
                .await
                .unwrap();
            proc.send(ProcessDest::from(parked_pid), atom("release_inner"))
                .unwrap();
            let _ = spawned
                .await
                .unwrap()
                .expect("outer_debugger_frame completes");
            (ids, mfas)
        })
        .await
        .unwrap();
    // Exact non-duplicated frame order:
    // `[inner_debugger_park/2, <native callback>, outer_debugger_frame/2, ... , <terminate process normally>]`.
    assert_eq!(*dbg_frame_ids.last().unwrap(), 0);
    for w in dbg_frame_ids.windows(2) {
        assert!(
            w[0] > w[1],
            "frame IDs must be strictly monotonic: {dbg_frame_ids:?}"
        );
    }
    assert_eq!(
        dbg_frame_mfas.first().cloned().flatten(),
        Some((atom("stage1_probe"), atom("inner_debugger_park"), 2)),
        "top frame must be inner_debugger_park/2: {dbg_frame_mfas:?}"
    );
    let inner_count = dbg_frame_mfas
        .iter()
        .filter(|m| **m == Some((atom("stage1_probe"), atom("inner_debugger_park"), 2)))
        .count();
    assert_eq!(
        inner_count, 1,
        "inner_debugger_park/2 must NOT be duplicated as a bogus Site::Native frame: {dbg_frame_mfas:?}"
    );
    assert!(
        dbg_frame_mfas
            .iter()
            .any(|m| *m == Some((atom("stage1_probe"), atom("outer_debugger_frame"), 2))),
        "outer_debugger_frame/2 must appear below native frame: {dbg_frame_mfas:?}"
    );

    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    let _ = timeout;
}

#[tokio::test]
async fn review_regressions_stacktrace_process_info_purge_drop_and_external_recv() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = tempfile::tempdir().expect("tempdir");
    let beam_bytes = compile_probe(&otp, tmp.path());
    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(beam_bytes),
    )
    .await
    .expect("VM boots");
    let node = vm.node();
    let timeout = Duration::from_secs(5);

    // ------------------------------------------------------------------------
    // 7. Review regression coverage:
    //    - Verbatim child `X2` stacktrace across `fun_async` `apply_caught` `?` rethrow
    //    - `process_info(Pid, current_stacktrace | catchlevel | current_location | last_calls)`
    //      while parked inside `fun_async`
    //    - Tail-call `check_process_code` (`TailReturn`) returning `false`
    //    - `ProcessSpec::thread` immediate startup `pdict_put` / `pdict_get`
    //    - Contained RAII `Drop` panic inside `fun_async`
    //    - External `with_process` cancelled `recv` + `try_recv` while `Suspended`
    // ------------------------------------------------------------------------
    let rethrown_mfs: Vec<(Atom, Atom)> = node
        .with_process(async |proc| {
            let rethrow_fun = proc
                .node()
                .fun_async(|cx: CallbackCtx, (tag,): (i64,)| async move {
                    let v: OwnedTerm = cx
                        .apply_caught("stage1_probe", "inner_raise_deep", &[tag])
                        .await?;
                    Ok::<_, CallbackError>(v)
                })
                .unwrap();
            proc.apply(
                "stage1_probe",
                "outer_catch_rethrow",
                &[
                    proc.node().encode_term(&rethrow_fun).unwrap(),
                    proc.node().encode_term(&99_i64).unwrap(),
                ],
            )
            .await
            .expect("outer_catch_rethrow catches rethrown child X2 trace")
        })
        .await
        .unwrap();
    assert_eq!(
        rethrown_mfs.first().cloned(),
        Some((atom("stage1_probe"), atom("inner_raise_leaf"))),
        "child X2 stacktrace must be preserved verbatim across fun_async `?` rethrow, got {rethrown_mfs:?}"
    );

    // `process_info` while parked inside `fun_async`, plus tail-call `check_process_code`:
    let (parked_catchlevel, parked_has_outer_st, tail_holds_old): (i64, bool, bool) = node
        .with_process(async |proc| {
            let (wait_tx, wait_rx) = tokio::sync::oneshot::channel::<()>();
            let rel_slot = Arc::new(std::sync::Mutex::new(Some(wait_tx)));
            let wait_slot = Arc::new(std::sync::Mutex::new(Some(wait_rx)));
            let wait_fun = proc
                .node()
                .fun_async(move |cx: CallbackCtx, (notify_pid,): (Pid,)| {
                    let wait_slot = Arc::clone(&wait_slot);
                    async move {
                        cx.send(ProcessDest::from(notify_pid), (atom("in_native"), cx.pid()))
                            .unwrap();
                        let rx = wait_slot.lock().unwrap().take();
                        if let Some(rx) = rx {
                            let _ = rx.await;
                        }
                        Ok::<_, CallbackError>(atom("done"))
                    }
                })
                .unwrap();
            let obs_pid = proc.self_pid();
            let node_cl = proc.node().clone();
            let wait_fun_cl = wait_fun.clone();
            let bg = tokio::spawn(async move {
                node_cl
                    .eval::<_, OwnedTerm>(
                        "stage1_probe",
                        "outer_with_catch_park",
                        vec![
                            node_cl.encode_term(&wait_fun_cl).unwrap(),
                            node_cl.encode_term(&obs_pid).unwrap(),
                        ],
                        Duration::from_secs(5),
                    )
                    .await
            });
            let p_pid = match proc.recv::<(Atom, Pid)>().await {
                Some(Delivery::Info((t, p))) if t.as_str() == "in_native" => p,
                other => panic!("expected in_native, got {other:?}"),
            };
            let (_, cl): (Atom, i64) = proc
                .apply(
                    "erlang",
                    "process_info",
                    &[
                        proc.node().encode_term(&p_pid).unwrap(),
                        proc.node().encode_term(&atom("catchlevel")).unwrap(),
                    ],
                )
                .await
                .expect("process_info(Pid, catchlevel) must not badarg");
            let (_, _loc): (Atom, OwnedTerm) = proc
                .apply(
                    "erlang",
                    "process_info",
                    &[
                        proc.node().encode_term(&p_pid).unwrap(),
                        proc.node().encode_term(&atom("current_location")).unwrap(),
                    ],
                )
                .await
                .expect("process_info(Pid, current_location) must not badarg");
            let (_, _lc): (Atom, OwnedTerm) = proc
                .apply(
                    "erlang",
                    "process_info",
                    &[
                        proc.node().encode_term(&p_pid).unwrap(),
                        proc.node().encode_term(&atom("last_calls")).unwrap(),
                    ],
                )
                .await
                .expect("process_info(Pid, last_calls) must not badarg");
            let (_, st_frames): (Atom, Vec<OwnedTerm>) = proc
                .apply(
                    "erlang",
                    "process_info",
                    &[
                        proc.node().encode_term(&p_pid).unwrap(),
                        proc.node()
                            .encode_term(&atom("current_stacktrace"))
                            .unwrap(),
                    ],
                )
                .await
                .expect("process_info(Pid, current_stacktrace)");
            let has_outer = st_frames.iter().any(|f| {
                f.decode::<(Atom, Atom, i64, OwnedTerm)>()
                    .is_ok_and(|(m, fun, _, _)| {
                        m == atom("stage1_probe") && fun == atom("outer_with_catch_park")
                    })
            });
            if let Some(tx) = rel_slot.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let _ = bg.await.unwrap().unwrap();

            // Tail-call purge check: load a temporary module v1 that tail-calls `fun_async`,
            // replace with v2 so v1 becomes `Old`, and verify `check_process_code(Pid, tmp_tail_mod)` is `false`!
            let tmp_dir = tempfile::tempdir().unwrap();
            let otp_loc = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
            let v1_erl = tmp_dir.path().join("tmp_tail_mod.erl");
            std::fs::write(
                &v1_erl,
                "-module(tmp_tail_mod).\n-export([entry/2]).\nentry(F, P) -> F(P).\n",
            )
            .unwrap();
            let erlc_out = output_bounded(
                Command::new(otp_loc.executable("erlc").unwrap())
                    .arg("-o")
                    .arg(tmp_dir.path())
                    .arg(&v1_erl)
                    .stdin(Stdio::null()),
                Duration::from_secs(10),
            );
            assert!(erlc_out.status.success(), "erlc tmp_tail_mod failed");
            let beam_bytes = std::fs::read(tmp_dir.path().join("tmp_tail_mod.beam")).unwrap();
            proc.node().load_beam_bytes(&beam_bytes).unwrap();

            let (t_tx, t_rx) = tokio::sync::oneshot::channel::<()>();
            let t_rx_slot = Arc::new(std::sync::Mutex::new(Some(t_rx)));
            let tail_fun = proc
                .node()
                .fun_async(move |cx: CallbackCtx, (notify_pid,): (Pid,)| {
                    let t_rx_slot = Arc::clone(&t_rx_slot);
                    async move {
                        cx.send(
                            ProcessDest::from(notify_pid),
                            (atom("tail_parked"), cx.pid()),
                        )
                        .unwrap();
                        let rx = t_rx_slot.lock().unwrap().take();
                        if let Some(rx) = rx {
                            let _ = rx.await;
                        }
                        Ok::<_, CallbackError>(atom("tail_done"))
                    }
                })
                .unwrap();
            let node_cl2 = proc.node().clone();
            let obs2 = proc.self_pid();
            let bg_tail = tokio::spawn(async move {
                node_cl2
                    .eval::<_, OwnedTerm>(
                        "tmp_tail_mod",
                        "entry",
                        vec![
                            node_cl2.encode_term(&tail_fun).unwrap(),
                            node_cl2.encode_term(&obs2).unwrap(),
                        ],
                        Duration::from_secs(5),
                    )
                    .await
            });
            let tail_pid = match proc.recv::<(Atom, Pid)>().await {
                Some(Delivery::Info((t, p))) if t.as_str() == "tail_parked" => p,
                other => panic!("expected tail_parked, got {other:?}"),
            };
            // Reload `tmp_tail_mod` so v1 moves to `Old` generation:
            proc.node().load_beam_bytes(&beam_bytes).unwrap();
            let holds_old: bool = proc
                .apply(
                    "erlang",
                    "check_process_code",
                    &[
                        proc.node().encode_term(&tail_pid).unwrap(),
                        proc.node().encode_term(&atom("tmp_tail_mod")).unwrap(),
                    ],
                )
                .await
                .unwrap();
            let _ = t_tx.send(());
            let _ = bg_tail.await.unwrap().unwrap();
            (cl, has_outer, holds_old)
        })
        .await
        .unwrap();
    assert!(
        parked_catchlevel >= 1,
        "catchlevel while parked inside fun_async must include outer BeamHome catch: {parked_catchlevel}"
    );
    assert!(
        parked_has_outer_st,
        "current_stacktrace while parked inside fun_async must include outer_with_catch_park"
    );
    assert!(
        !tail_holds_old,
        "tail-called fun_async (TailReturn) must NOT hold old caller module code"
    );

    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    let _ = timeout;
}

#[tokio::test]
async fn review_regressions_startup_pdict_contained_drop_and_external_recv() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = tempfile::tempdir().expect("tempdir");
    let beam_bytes = compile_probe(&otp, tmp.path());
    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(beam_bytes),
    )
    .await
    .expect("VM boots");
    let node = vm.node();
    let timeout = Duration::from_secs(5);

    // Startup `pdict_put` / `pdict_get` on `ProcessSpec::thread`, contained `Drop` panic,
    // and external `with_process` cancelled `recv` + `try_recv` while `Suspended`:
    let (pdict_prev, pdict_read) = {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _th = node
            .spawn_process(ProcessSpec::thread(move |mut ctx| {
                let prev = ctx
                    .pdict_put::<i64, i64>("boot_key", &1234)
                    .expect("startup pdict_put must not race scheduler_attached");
                let cur = ctx
                    .pdict_get::<i64>("boot_key")
                    .expect("startup pdict_get")
                    .expect("stored value");
                let _ = tx.send((prev, cur));
                Ok(())
            }))
            .await
            .unwrap();
        rx.await.unwrap()
    };
    assert_eq!((pdict_prev, pdict_read), (None, 1234));

    // Contained RAII `Drop` panic when `AsyncFutureHome` is dropped on return AND on `exit(Pid, kill)`:
    let (drop_on_return_ok, scheduler_survived_kill): (bool, i64) = node
        .with_process(async |proc| {
            struct PanicOnDrop(bool);
            impl Drop for PanicOnDrop {
                fn drop(&mut self) {
                    if self.0 {
                        panic!("deliberate RAII drop panic on AsyncFutureHome teardown");
                    }
                }
            }
            // Case A1: `fun_async` future panics in `Drop` at completion -> caught as `EvalError::Raised`!
            struct ReadyThenPanicOnDrop;
            impl std::future::Future for ReadyThenPanicOnDrop {
                type Output = Result<Atom, CallbackError>;
                fn poll(
                    self: std::pin::Pin<&mut Self>,
                    _cx: &mut std::task::Context<'_>,
                ) -> std::task::Poll<Self::Output> {
                    std::task::Poll::Ready(Ok(atom("ok_before_drop_panic")))
                }
            }
            impl Drop for ReadyThenPanicOnDrop {
                fn drop(&mut self) {
                    panic!("deliberate Future::drop panic after Poll::Ready");
                }
            }
            let f_ret = proc
                .node()
                .fun_async(|_cx: CallbackCtx, (): ()| ReadyThenPanicOnDrop)
                .unwrap();
            let ret_res: Result<OwnedTerm, _> = proc
                .apply_caught(
                    "erlang",
                    "apply",
                    &[
                        proc.node().encode_term(&f_ret).unwrap(),
                        proc.node().encode_term(&Vec::<OwnedTerm>::new()).unwrap(),
                    ],
                )
                .await;

            // Case A2: root `ProcessSpec::async_task` returns `Poll::Ready(Ok(()))` and panics in `Future::drop`
            // when `AsyncFutureHome` is torn down at actor completion!
            struct RootTaskPanicOnDrop;
            impl std::future::Future for RootTaskPanicOnDrop {
                type Output = Result<(), dreamvm_host_runtime::ProcessExit>;
                fn poll(
                    self: std::pin::Pin<&mut Self>,
                    _cx: &mut std::task::Context<'_>,
                ) -> std::task::Poll<Self::Output> {
                    std::task::Poll::Ready(Ok(()))
                }
            }
            impl Drop for RootTaskPanicOnDrop {
                fn drop(&mut self) {
                    panic!("deliberate root Future::drop panic on actor teardown");
                }
            }
            let root_drop_res = proc
                .node()
                .spawn_process(ProcessSpec::async_task(|_ctx| RootTaskPanicOnDrop))
                .await;
            assert!(
                root_drop_res.is_err(),
                "RootTaskPanicOnDrop panic must surface as InitFailed without crashing dream-sched"
            );

            // Case B: future holds `PanicOnDrop(true)` across `.await` while parked, then `exit(Pid, kill)`
            // destroys `Actor` + `caller_frames` / `AsyncFutureHome` inside `terminate_actor`'s `drop_contained`!
            let (k_tx, k_rx) = tokio::sync::oneshot::channel::<()>();
            let k_rx_slot = Arc::new(std::sync::Mutex::new(Some(k_rx)));
            let me = proc.self_pid();
            let f_kill = proc
                .node()
                .fun_async(move |cx: CallbackCtx, (obs,): (Pid,)| {
                    let k_rx_slot = Arc::clone(&k_rx_slot);
                    async move {
                        let _held_across_await = PanicOnDrop(true);
                        cx.send(ProcessDest::from(obs), (atom("kill_me"), cx.pid()))
                            .unwrap();
                        let rx = k_rx_slot.lock().unwrap().take();
                        if let Some(rx) = rx {
                            let _ = rx.await;
                        }
                        Ok::<_, CallbackError>(atom("never"))
                    }
                })
                .unwrap();
            let node_cl = proc.node().clone();
            let _bg_kill = tokio::spawn(async move {
                let _ = node_cl
                    .eval::<_, OwnedTerm>(
                        "erlang",
                        "apply",
                        vec![
                            node_cl.encode_term(&f_kill).unwrap(),
                            node_cl.encode_term(&vec![me]).unwrap(),
                        ],
                        Duration::from_secs(5),
                    )
                    .await;
            });
            let victim_pid = match proc.recv::<(Atom, Pid)>().await {
                Some(Delivery::Info((t, p))) if t.as_str() == "kill_me" => p,
                other => panic!("expected kill_me, got {other:?}"),
            };
            let _: bool = proc
                .apply(
                    "erlang",
                    "exit",
                    &[
                        proc.node().encode_term(&victim_pid).unwrap(),
                        proc.node().encode_term(&atom("kill")).unwrap(),
                    ],
                )
                .await
                .unwrap();
            drop(k_tx);
            // Prove the scheduler shard survived both `Drop` panics and still executes BEAM code!
            let alive_check: Atom = proc
                .apply("stage1_probe", "sleep_beam", &[1_i64])
                .await
                .unwrap();
            assert_eq!(alive_check, atom("beam_slept_full"));
            let survived: i64 = proc.apply("erlang", "+", &[40_i64, 2_i64]).await.unwrap();
            (ret_res.is_err(), survived)
        })
        .await
        .unwrap();
    assert!(
        drop_on_return_ok,
        "ReadyThenPanicOnDrop panic must surface as caught EvalError::Raised"
    );
    assert_eq!(
        scheduler_survived_kill, 42,
        "scheduler shard must survive Drop panic during exit(Pid, kill) actor teardown"
    );

    // External `with_process` `select!` dropping `recv()` preserves mail & `try_recv()` returns `None` when `Suspended`:
    let ext_preserved: i64 = node
        .with_process(async |proc| {
            let me = proc.self_pid();
            // Suspend ourselves transiently from a helper task and verify `try_recv` returns `None` without deadlocking!
            let node_cl = proc.node().clone();
            let (sus_tx, sus_rx) = tokio::sync::oneshot::channel();
            let (res_tx, res_rx) = tokio::sync::oneshot::channel();
            let me_cl = me.clone();
            let helper = tokio::spawn(async move {
                node_cl
                    .with_process(async |h| {
                        let _: bool = h
                            .apply("erlang", "suspend_process", std::slice::from_ref(&me_cl))
                            .await
                            .unwrap();
                        let _ = sus_tx.send(());
                        let _ = res_rx.await;
                        let _: bool = h
                            .apply("erlang", "resume_process", &[me_cl])
                            .await
                            .unwrap();
                    })
                    .await
                    .unwrap();
            });
            sus_rx.await.unwrap();
            assert!(
                matches!(
                    proc.try_recv::<i64>(),
                    Err(dreamvm_host_runtime::TryRecvError::Empty)
                ),
                "try_recv on a Suspended external home must return Empty immediately without deadlocking"
            );
            let _ = res_tx.send(());
            helper.await.unwrap();

            // Send `777` while racing a cancelled `recv()` inside `tokio::select!`:
            proc.send(ProcessDest::from(me), 777_i64).unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
            tokio::select! {
                biased;
                () = std::future::ready(()) => {}
                _ = proc.recv::<i64>() => unreachable!("biased ready wins"),
            }
            match proc.recv::<i64>().await {
                Some(Delivery::Info(v)) => v,
                other => panic!("cancelled external recv must preserve message 777, got {other:?}"),
            }
        })
        .await
        .unwrap();
    assert_eq!(ext_preserved, 777);

    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    let _ = timeout;
}

async fn futures_poll_once<F: std::future::Future + Unpin>(mut fut: std::pin::Pin<&mut F>) {
    core::future::poll_fn(|cx| {
        let _ = fut.as_mut().poll(cx);
        core::task::Poll::Ready(())
    })
    .await;
}

#[test]
fn sim_cluster_reclaims_quiescent_cold_box_and_breaks_call_deadline_ties_in_favor_of_queued_reply()
{
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = tempfile::tempdir().expect("tempdir");
    let erl_src = r#"-module(sim_stage1).
-export([run_fun_then_wait/1, add1/1]).

add1(X) -> X + 1.

run_fun_then_wait(F) ->
    V = F(41),
    receive
        {finish, K} -> V + K
    end.
"#;
    let erl_path = tmp.path().join("sim_stage1.erl");
    std::fs::write(&erl_path, erl_src).unwrap();
    let st = output_bounded(
        Command::new(otp.executable("erlc").expect("erlc"))
            .arg("-o")
            .arg(tmp.path())
            .arg(&erl_path)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .stdin(Stdio::null()),
        Duration::from_secs(10),
    );
    assert!(st.status.success());
    let beam_bytes = std::fs::read(tmp.path().join("sim_stage1.beam")).unwrap();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&beam_bytes, &atoms).unwrap());

    // 1. Register an async `NativeCallable` in `cs.resources`, call it from a pure-BEAM actor,
    //    park across a timer, re-enter BEAM (`add1/1`), return to the pure-BEAM actor, and
    //    verify `actor.exec.cold_suspended.is_none()` once back in quiescent `receive`!
    struct SimAsyncCallable;
    impl NativeCallableObj for SimAsyncCallable {
        fn arity(&self) -> u8 {
            1
        }
        fn uniq(&self) -> u128 {
            0x51A6_E101
        }
        fn creator_pid(&self) -> RawWord {
            RawWord::nil()
        }
        fn close(&self) {}
        fn is_closed(&self) -> bool {
            false
        }
        fn is_reentrant_async(&self) -> bool {
            true
        }
        fn invoke(
            &self,
            _caller_pid: RawWord,
            args: &[RawWord],
            _heap: &mut RegionOwner,
            _atoms: &AtomTable,
            _resources: &SharedColdResourceTable,
        ) -> NativeCallableResult {
            let x = args[0].as_small().unwrap_or(0);
            let factory: dreamvm_core_actor::BoxedAsyncFunFactory =
                Box::new(move |pid, dir, slot| {
                    Box::new(AsyncFutureHome::new(pid, dir, move |handle| async move {
                        handle.sleep_ms(5).await;
                        let ret = handle
                            .apply_beam(
                                "sim_stage1",
                                "add1",
                                vec![DetachedTerm::immediate(RawWord::small(x))],
                            )
                            .await;
                        *slot.lock().unwrap() = Some(AsyncFunOutcome::Returned(ret));
                        RawWord::atom(ATOM_OK)
                    }))
                });
            NativeCallableResult::ParkAsync(Box::new(factory))
        }
    }

    let cold_ref = cs
        .resources
        .alloc_native_callable(Arc::new(SimAsyncCallable));
    let cs = Arc::new(cs);
    let mut sim =
        SimCluster::with_code_and_atoms(1, 0x51A6_E100, Arc::clone(&cs), Arc::clone(&atoms));

    let fun_det = {
        let mut h = RegionOwner::with_capacity(32, 0);
        let mod_atom = atoms.intern("dreamvm_native_fun");
        let packed = (u64::from(mod_atom) << 32) | 1;
        h.cold.insert_clone(&cold_ref);
        let cid = cold_ref.id();
        let ch_idx = h.alloc_young(2);
        h.young[ch_idx] = cold_handle_header(cid.kind, cid.generation);
        h.young[ch_idx + 1] = RawWord(u64::from(cid.slot_idx));
        let cold_w = RawWord::direct(TAG_BOXED, SPACE_YOUNG, ch_idx);
        let idx = h.alloc_young(3);
        h.young[idx] = RawWord::closure_header(1, CLOSURE_FLAG_NATIVE_FUN);
        h.young[idx + 1] = RawWord(packed);
        h.young[idx + 2] = cold_w;
        let w = RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx);
        DetachedTerm::from_owner(&mut h, w)
    };

    let beam_pid = sim.spawn_beam_mfa("sim_stage1", "run_fun_then_wait", &[fun_det]);
    sim.run_until_quiescent(64, 2_000);
    sim.shards[0].advance_timers_to(10);
    sim.run_until_quiescent(64, 2_000);

    {
        let (_, _, slot_idx) = beam_pid.as_pid().unwrap();
        let actor = sim.shards[0].slots[slot_idx as usize]
            .as_ref()
            .expect("beam actor alive");
        assert!(
            actor.exec.cold_suspended.is_none(),
            "ColdSuspendedState must be reclaimed back to None once pure-BEAM caller returns to quiescence"
        );
    }

    // Finish the actor and verify `41 + 1 + 100 == 142`:
    let mut fin_heap = RegionOwner::with_capacity(16, 0);
    let fin_tup = dreamvm_core_actor::BeamEncode::encode_to_owner(
        &(RawWord::atom(atoms.intern("finish")), 100_i64),
        &mut fin_heap,
    );
    assert!(sim.dir.send_signal(
        beam_pid,
        SignalEnvelope::Message {
            from: beam_pid,
            payload: DetachedTerm::from_owner(&mut fin_heap, fin_tup),
        }
    ));
    sim.run_until_quiescent(64, 2_000);
    assert!(matches!(
        sim.completed_record(beam_pid).unwrap().normal_return,
        Some(DetachedTerm::Immediate(w)) if w.as_small() == Some(142)
    ));

    // 2. Post-timeout signal drain tie-break on `TIMER_KIND_CALL_DEADLINE`:
    //    Park an `AsyncFutureHome` waiting on `call_gen_server_timeout(..., Some(20))`,
    //    enqueue its reply signal into `shard.signal_queue` WITHOUT stepping, then advance
    //    timers to `35ms`: `advance_timers_to` must drain the queued reply BEFORE expiring
    //    the deadline so the caller observes `Ok(777)` instead of `Err(Timeout)`!
    let dummy_srv = sim.spawn_async_future(|handle| async move {
        let _ = handle.recv().await;
        let _ = handle.recv().await;
        RawWord::atom(ATOM_OK)
    });
    let caller_pid = sim.spawn_async_future(move |handle| async move {
        let res = handle
            .call_gen_server_timeout(
                dummy_srv,
                DetachedTerm::immediate(RawWord::small(1)),
                CallDeadline::from_timeout(Duration::from_millis(20)),
            )
            .await;
        match res {
            Ok(DetachedTerm::Immediate(w)) => RawWord::small(w.as_small().unwrap_or(-1)),
            Ok(_) => RawWord::small(-2),
            Err(_) => RawWord::small(-999),
        }
    });
    sim.shards[0].drain_spawns_and_signals();
    while sim.shards[0].step_one_turn(64) {
        sim.shards[0].drain_spawns_and_signals();
    }

    // Extract the registered `alias_ref` from `caller_pid`'s `call_waits` and enqueue a
    // PID-addressed `{Ref, 777}` reply signal right before advancing the wheel past 20ms!
    let (alias_ref, due_ms) = {
        let (_, _, slot_idx) = caller_pid.as_pid().unwrap();
        let actor = sim.shards[0].slots[slot_idx as usize].as_ref().unwrap();
        let cw = &actor.exec.cold_suspended.as_ref().unwrap().call_waits[0];
        assert!(cw.timer_token.is_some());
        (
            cw.alias_ref,
            sim.shards[0]
                .timer_wheel
                .next_deadline_hint_ms
                .saturating_add(5),
        )
    };
    let reply_sig = {
        let mut h = RegionOwner::with_capacity(16, 0);
        let ref_w = dreamvm_core_actor::kernel::alloc_local_ref_on_owner(&mut h, alias_ref);
        let tup_w = h.try_alloc_tuple(&[ref_w, RawWord::small(777)]).unwrap();
        SignalEnvelope::Message {
            from: dummy_srv,
            payload: DetachedTerm::from_owner(&mut h, tup_w),
        }
    };
    assert!(sim.dir.send_signal(caller_pid, reply_sig));
    let _ = TIMER_KIND_CALL_DEADLINE;
    // Advance past the 20ms deadline while the reply sits in the actor's incoming signal queue:
    sim.shards[0].advance_timers_to(due_ms);
    sim.run_until_quiescent(64, 2_000);
    assert!(
        matches!(
            sim.completed_record(caller_pid).unwrap().normal_return,
            Some(DetachedTerm::Immediate(w)) if w.as_small() == Some(777)
        ),
        "queued reply at deadline expiry must win the OTP post-timeout tie-break"
    );
}

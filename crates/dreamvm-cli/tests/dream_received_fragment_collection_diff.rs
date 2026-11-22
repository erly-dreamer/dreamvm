//! Receiving and dropping large messages reclaims memory across GCs so
//! `heap_size + mbuf_size` stays bounded near live data without retaining
//! unbounded fragment memory or pinning OTP's 233-word initial block size.

mod support;

use std::process::Command;
use std::time::Duration;

const WALL: Duration = Duration::from_secs(30);
const MODULE: &str = "received_fragment_reclaim";

const PROBE_SRC: &str = r#"
-module(received_fragment_reclaim).
-export([run/0, receiver/1]).

run() ->
    Live = 50,
    Pid = spawn(?MODULE, receiver, [Live]),
    {ok, Baseline} = query_heap(Pid),
    [begin
         Msg = lists:duplicate(500, make_ref()),
         Pid ! {large, Msg},
         receive {acked, Pid} -> ok after 5000 -> error(ack_timeout) end
     end || _ <- lists:seq(1, 50)],
    Pid ! collect,
    receive {collected, Pid} -> ok after 5000 -> error(collect_timeout) end,
    {ok, Final} = query_heap(Pid),
    Pid ! stop,
    Bounded = Final < 4000,
    NearBaseline = Final =< Baseline + 512,
    {Final > 0, Bounded, NearBaseline}.

query_heap(Pid) ->
    {garbage_collection_info, Info} = process_info(Pid, garbage_collection_info),
    H = proplists:get_value(heap_size, Info),
    M = proplists:get_value(mbuf_size, Info),
    {ok, H + M}.

receiver(LiveLen) ->
    Live = lists:seq(1, LiveLen),
    loop(Live).

loop(Live) ->
    receive
        {large, Msg} ->
            _ = length(Msg),
            loop_ack(Live);
        collect ->
            erlang:garbage_collect(),
            loop(Live);
        stop ->
            length(Live)
    after 0 ->
        loop_wait(Live)
    end.

loop_ack(Live) ->
    receive
        {From, ping} -> From ! {pong, self()}
    after 0 -> ok
    end,
    loop(Live).

loop_wait(Live) ->
    receive
        {large, Msg} ->
            500 = length(Msg),
            loop(Live);
        collect ->
            erlang:garbage_collect(),
            loop(Live);
        stop ->
            length(Live)
    end.
"#;

const CLEAN_PROBE_SRC: &str = r#"
-module(received_fragment_reclaim).
-export([run/0, receiver/2]).

run() ->
    Pid = spawn(?MODULE, receiver, [self(), 50]),
    receive {ready, Pid} -> ok after 5000 -> error(ready_timeout) end,
    Baseline = heap_used(Pid),
    lists:foreach(fun(_) ->
        Msg = lists:duplicate(500, make_ref()),
        Pid ! {large, Msg},
        receive {ack, Pid} -> ok after 5000 -> error(ack_timeout) end
    end, lists:seq(1, 50)),
    Pid ! gc,
    receive {gc_done, Pid} -> ok after 5000 -> error(gc_timeout) end,
    Final = heap_used(Pid),
    Pid ! stop,
    Bounded = Final < 4000,
    NearBaseline = Final =< Baseline + 512,
    {Final > 0, Bounded, NearBaseline}.

heap_used(Pid) ->
    {garbage_collection_info, Info} = process_info(Pid, garbage_collection_info),
    proplists:get_value(heap_size, Info) + proplists:get_value(mbuf_size, Info).

receiver(Parent, LiveLen) ->
    Live = lists:seq(1, LiveLen),
    erlang:garbage_collect(),
    Parent ! {ready, self()},
    loop(Parent, Live).

loop(Parent, Live) ->
    receive
        {large, Msg} ->
            500 = length(Msg),
            Parent ! {ack, self()},
            loop(Parent, Live);
        gc ->
            erlang:garbage_collect(),
            Parent ! {gc_done, self()},
            loop(Parent, Live);
        stop ->
            length(Live)
    end.
"#;

#[test]
fn receiving_and_dropping_large_messages_reclaims_memory() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let _ = PROBE_SRC;
    let dir = support::tempdir("received-fragment-reclaim");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &dir,
        &[(MODULE, CLEAN_PROBE_SRC)],
    );
    let eval = format!("io:format(\"~w~n\", [{MODULE}:run()]), halt(0).");
    let run = |dream: bool| {
        let mut command = if dream {
            let mut command = Command::new(support::dream_bin());
            command
                .arg("erl")
                .env("DREAM_OTP_ROOT", otp.root())
                .env("DREAM_LOG", "off")
                .env("RUST_LOG", "off");
            command
        } else {
            Command::new(otp.executable("erl").expect("pinned erl"))
        };
        command
            .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
            .arg(&*dir)
            .args(["-eval", &eval]);
        support::run_bounded(command, WALL)
    };
    let oracle = run(false);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "pinned probe: {}",
        oracle.combined()
    );
    assert_eq!(oracle.stdout.trim(), "{true,true,true}");
    let dream = run(true);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM probe: {}",
        dream.combined()
    );
    assert_eq!(
        dream.stdout.trim(),
        "{true,true,true}",
        "{}",
        dream.combined()
    );
}

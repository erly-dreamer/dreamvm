//! `erlang:system_monitor/2` events against the pinned OTP.
//!
//! Each probe arms one kind of event and checks the behavioral contract:
//! - `large_heap`: fires on clearly-over-limit heaps, does not fire on
//!   clearly-under-limit heaps or on the monitor process itself, and reports
//!   sorted `Info` proplist keys matching OTP.
//! - `long_gc`: fires on real GC work exceeding a small (0 ms -> clamped 1 ms)
//!   threshold, does not fire under a large threshold or on the monitor itself,
//!   and reports sorted `Info` proplist keys matching OTP.
//! - `long_schedule`: fires on real compute work exceeding a small threshold,
//!   does not fire under a large threshold or on the monitor itself, and reports
//!   sorted `Info` proplist keys matching OTP.
//! - `long_message_queue`: fires on reaching `On` and falling to `Off`
//!   (hysteresis), and drops when the monitor exits.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// Shared helpers of every probe.
const HELPERS: &str = r#"
out(Tag, Value) -> io:format("~p|~w~n", [Tag, Value]).
%% The events about `P` of kind `Tag`, once every event it caused was delivered.
drain(P, Tag) ->
    Ref = erlang:trace_delivered(P),
    receive {trace_delivered, P, Ref} -> ok end,
    drain_now(P, Tag).
drain_now(P, Tag) ->
    receive {monitor, P, Tag, Info} -> [Info | drain_now(P, Tag)] after 50 -> [] end.
wait_down(P) ->
    Ref = monitor(process, P),
    receive {'DOWN', Ref, process, P, _} -> ok end.
sorted_keys(Info) -> lists:sort(proplists:get_keys(Info)).
"#;

fn run(label: &str, body: &str) -> (Vec<String>, Vec<String>) {
    let Some(otp) = otp_root() else {
        return (Vec::new(), Vec::new());
    };
    let source = format!("#!/usr/bin/env escript\n%%! -noshell\n-mode(compile).\n{body}{HELPERS}");
    let script = support::executable_tempfile(label, ".escript", source);
    let otp_out = result_lines(&run_otp_escript(&otp, &script, &[]));
    let dream_raw = run_dream_escript(&otp, &script, &[]);
    let dream_out = result_lines(&dream_raw);
    assert_result_lines_match(&dream_out, &otp_out, &dream_raw, label);
    (otp_out, dream_out)
}

fn row<'a>(lines: &'a [String], tag: &str) -> &'a str {
    lines
        .iter()
        .find_map(|line| line.strip_prefix(&format!("{tag}|")))
        .unwrap_or_else(|| panic!("no {tag} row in {lines:?}"))
}

const LARGE_HEAP: &str = r#"
-export([grow/0]).
main(_) ->
    Self = self(),
    erlang:system_monitor(Self, [{large_heap, 16384}]),
    P = spawn(?MODULE, grow, []),
    wait_down(P),
    Events = drain(P, large_heap),
    out(grow_fired, length(Events) >= 1),
    out(grow_keys, lists:usort([sorted_keys(I) || I <- Events])),
    out(grow_valid, lists:all(fun(I) ->
        Block = proplists:get_value(heap_block_size, I, 0),
        OldBlock = proplists:get_value(old_heap_block_size, I, 0),
        Stack = proplists:get_value(stack_size, I, -1),
        Heap = proplists:get_value(heap_size, I, -1),
        Old = proplists:get_value(old_heap_size, I, -1),
        is_integer(Stack) andalso Stack >= 0 andalso
        is_integer(Heap) andalso Heap >= 0 andalso
        is_integer(Old) andalso Old >= 0 andalso
        (Block + OldBlock >= 16384)
    end, Events)),
    L = lists:seq(1, 40000),
    erlang:garbage_collect(),
    out(own, {length(L), drain(Self, large_heap)}),
    %% Clearly-under vs clearly-over thresholds (no Fibonacci boundary pin).
    erlang:system_monitor(Self, [{large_heap, 10000000}]),
    Q = spawn(?MODULE, grow, []),
    wait_down(Q),
    out(under_limit, drain(Q, large_heap)),
    {Self, Previous} = erlang:system_monitor(undefined),
    out(off, Previous).
grow() -> L = lists:seq(1, 30000), erlang:garbage_collect(), length(L).
"#;

#[test]
fn large_heap_reports_collections_above_limit_with_sorted_info_keys() {
    let (otp, _) = run("system-monitor-large-heap", LARGE_HEAP);
    if otp.is_empty() {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    }
    assert_eq!(row(&otp, "grow_fired"), "true", "{otp:?}");
    assert_eq!(row(&otp, "grow_valid"), "true", "{otp:?}");
    assert_eq!(row(&otp, "own"), "{40000,[]}");
    assert_eq!(row(&otp, "under_limit"), "[]");
}

const LONG_GC: &str = r#"
-export([collect/0]).
main(_) ->
    Self = self(),
    %% {long_gc, 0} clamps to minimum threshold (1 ms).
    erlang:system_monitor(Self, [{long_gc, 0}]),
    P = spawn(?MODULE, collect, []),
    wait_down(P),
    Events = drain(P, long_gc),
    out(slow_fired, length(Events) >= 1),
    out(slow_keys, lists:usort([sorted_keys(I) || I <- Events])),
    out(slow_valid, lists:all(fun(I) ->
        Timeout = proplists:get_value(timeout, I, 0),
        Stack = proplists:get_value(stack_size, I, -1),
        is_integer(Timeout) andalso Timeout >= 1 andalso
        is_integer(Stack) andalso Stack >= 0
    end, Events)),
    erlang:garbage_collect(),
    out(own, drain(Self, long_gc)),
    erlang:system_monitor(Self, [{long_gc, 60000}]),
    Q = spawn(?MODULE, collect, []),
    wait_down(Q),
    out(under_limit, drain(Q, long_gc)),
    {Self, Previous} = erlang:system_monitor(undefined),
    out(off, Previous).
collect() ->
    Data = [{I, I} || I <- lists:seq(1, 500000)],
    erlang:garbage_collect(),
    length(Data).
"#;

#[test]
fn long_gc_reports_slow_real_collections_with_sorted_info_keys() {
    let (otp, _) = run("system-monitor-long-gc", LONG_GC);
    if otp.is_empty() {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    }
    assert_eq!(row(&otp, "slow_fired"), "true", "{otp:?}");
    assert_eq!(row(&otp, "slow_valid"), "true", "{otp:?}");
    assert_eq!(row(&otp, "own"), "[]");
    assert_eq!(row(&otp, "under_limit"), "[]");
}

const LONG_SCHEDULE: &str = r#"
-export([waiter/1, sleeper/0]).
main(_) ->
    Self = self(),
    erlang:system_monitor(Self, [{long_schedule, 1}]),
    P = spawn(?MODULE, waiter, [Self]),
    receive {ready, P} -> ok end,
    P ! go,
    WaiterEvents = drain(P, long_schedule),
    P ! stop,
    out(waiter_fired, length(WaiterEvents) >= 1),
    out(waiter_keys, lists:usort([sorted_keys(I) || I <- WaiterEvents])),
    out(waiter_valid, lists:all(fun(I) ->
        proplists:get_value(timeout, I, 0) >= 1
    end, WaiterEvents)),
    Q = spawn(?MODULE, sleeper, []),
    wait_down(Q),
    ExitEvents = drain(Q, long_schedule),
    out(exiting_fired, length(ExitEvents) >= 1),
    out(exiting_keys, lists:usort([sorted_keys(I) || I <- ExitEvents])),
    heavy_turn(),
    out(own, drain(Self, long_schedule)),
    erlang:system_monitor(Self, [{long_schedule, 60000}]),
    R = spawn(?MODULE, sleeper, []),
    wait_down(R),
    out(under_limit, drain(R, long_schedule)),
    {Self, Previous} = erlang:system_monitor(undefined),
    out(off, Previous).
waiter(Parent) ->
    Pairs = [{I, I} || I <- lists:seq(1, 400000)],
    Parent ! {ready, self()},
    receive go -> ok end,
    T = ets:new(ls_waiter, [set]),
    true = ets:insert(T, Pairs),
    ets:delete(T),
    receive stop -> ok end.
sleeper() ->
    Pairs = [{I, I} || I <- lists:seq(1, 400000)],
    erlang:yield(),
    T = ets:new(ls_sleeper, [set]),
    true = ets:insert(T, Pairs),
    ets:delete(T).
heavy_turn() ->
    Pairs = [{I, I} || I <- lists:seq(1, 400000)],
    erlang:yield(),
    T = ets:new(ls_own, [set]),
    true = ets:insert(T, Pairs),
    ets:delete(T).
"#;

#[test]
fn long_schedule_reports_slow_turns_with_sorted_info_keys() {
    let (otp, _) = run("system-monitor-long-schedule", LONG_SCHEDULE);
    if otp.is_empty() {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    }
    assert_eq!(row(&otp, "waiter_fired"), "true", "{otp:?}");
    assert_eq!(row(&otp, "waiter_valid"), "true", "{otp:?}");
    assert_eq!(row(&otp, "exiting_fired"), "true", "{otp:?}");
    assert_eq!(row(&otp, "own"), "[]");
    assert_eq!(row(&otp, "under_limit"), "[]");
}

/// The queue-length steps of OTP's `system_monitor_long_message_queue`, with
/// a proxy monitoring the probe's own queue, then a busy process that never
/// reads its queue, a dynamic session's tracer, and a monitor that exits.
const LONG_MESSAGE_QUEUE: &str = r#"
-export([proxy/1, busy/0]).
main(_) ->
    Self = self(),
    Proxy = spawn_link(?MODULE, proxy, [Self]),
    erlang:system_monitor(Proxy, [{long_message_queue, {50, 100}}]),
    erlang:yield(),
    step(below_on, fun() -> send(99) end),
    step(reach_on, fun() -> send(1) end),
    step(stay_long, fun() -> send(10) end),
    step(fall_above_off, fun() -> take(50) end),
    step(rise_while_long, fun() -> send(50) end),
    step(fall_to_off, fun() -> take(60) end),
    step(reach_on_again, fun() -> send(50) end),
    step(fall_to_off_again, fun() -> take(50) end),
    step(empty, fun() -> take(50) end),
    out(empty_len, process_info(self(), message_queue_len)),
    unlink(Proxy),
    exit(Proxy, kill),
    wait_down(Proxy),
    out(after_monitor_exit, erlang:system_monitor()),
    erlang:system_monitor(Self, [{long_message_queue, {50, 100}}]),
    send(100),
    out(own_queue, receive {monitor, Self, long_message_queue, _} = M -> M after 100 -> none end),
    take(100),
    Busy = spawn_opt(?MODULE, busy, [], [{priority, low}]),
    [Busy ! hello || _ <- lists:seq(1, 99)],
    out(busy_below, receive {monitor, Busy, long_message_queue, B0} -> B0 after 200 -> none end),
    Busy ! hello,
    out(busy_reach, receive {monitor, Busy, long_message_queue, B1} -> B1 after 2000 -> none end),
    exit(Busy, kill),
    erlang:system_monitor(undefined),
    Session = trace:session_create(sysmon_lmq, Self, []),
    out(session_set, trace:system(Session, long_message_queue, {1, 3})),
    Idle = spawn(fun() -> receive stop -> ok end end),
    [Idle ! hello || _ <- lists:seq(1, 3)],
    out(session, receive {monitor, Idle, long_message_queue, B2} -> B2 after 2000 -> none end),
    exit(Idle, kill),
    trace:session_destroy(Session).
step(Tag, F) ->
    F(),
    out(Tag, receive {monitor, _, long_message_queue, Long} -> Long after 200 -> none end).
send(N) -> [self() ! hello || _ <- lists:seq(1, N)], ok.
take(N) -> [receive hello -> ok end || _ <- lists:seq(1, N)], ok.
proxy(To) -> receive M -> To ! M end, proxy(To).
busy() -> _ = lists:seq(1, 10000), busy().
"#;

#[test]
fn long_message_queue_reports_reaching_on_and_falling_to_off_like_otp() {
    let (otp, _) = run("system-monitor-long-message-queue", LONG_MESSAGE_QUEUE);
    if otp.is_empty() {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    }
    for (tag, expected) in [
        ("below_on", "none"),
        ("reach_on", "true"),
        ("stay_long", "none"),
        ("fall_above_off", "none"),
        ("rise_while_long", "none"),
        ("fall_to_off", "false"),
        ("reach_on_again", "true"),
        ("fall_to_off_again", "false"),
        ("empty", "none"),
        ("empty_len", "{message_queue_len,0}"),
        ("after_monitor_exit", "undefined"),
        ("own_queue", "none"),
        ("busy_below", "none"),
        ("busy_reach", "true"),
        ("session", "true"),
    ] {
        assert_eq!(row(&otp, tag), expected, "{tag} in {otp:?}");
    }
}

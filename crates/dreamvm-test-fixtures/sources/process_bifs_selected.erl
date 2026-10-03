%% Selected process BIF evidence keeps VM-local identities inside real BEAM.
-module(process_bifs_selected).
-export([group/1, external_group/1, timer/1]).

group(unset) -> group_leader() =:= self();
group(set) ->
    Original = group_leader(),
    Leader = spawn(fun() -> receive stop -> ok end end),
    try
        true = group_leader(Leader, self()),
        group_leader() =:= Leader
    after
        true = group_leader(Original, self()),
        exit(Leader, kill)
    end;
group(success) ->
    Leader = spawn(fun() -> receive stop -> ok end end),
    Target = spawn(fun() ->
        receive {inspect, Caller} -> Caller ! {observed_leader, self(), group_leader()} end
    end),
    try
        true = group_leader(Leader, Target),
        Target ! {inspect, self()},
        receive {observed_leader, Target, Observed} -> Observed =:= Leader end
    after
        exit(Target, kill),
        exit(Leader, kill)
    end;
group(non_pid_leader) -> group_leader(42, self());
group(non_pid_target) -> group_leader(self(), 42);
group(dead_target) ->
    {Pid, Ref} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', Ref, process, Pid, normal} -> ok end,
    group_leader(self(), Pid).

external_group(Leader) ->
    true = group_leader(Leader, self()),
    group_leader().

%% erl_hl_timer.c::parse_timeout_pos uses an inclusive monotonic end.
%% The fixed boundary belongs to the pinned OTP build used by the old tests.
timer(start_relative_over_end) -> erlang:start_timer(8646912283000 + 1000000, self(), x);
timer(send_relative_over_end) -> erlang:send_after(8646912283000 + 1000000, self(), x);
timer(start_absolute_over_end) -> erlang:start_timer(8646912283001, self(), x, [{abs,true}]);
timer(send_absolute_over_end) -> erlang:send_after(8646912283001, self(), x, [{abs,true}]);
timer(at_end) ->
    Ref = erlang:start_timer(8646912283000, self(), x, [{abs,true}]),
    Remaining = erlang:cancel_timer(Ref),
    {is_reference(Ref), is_integer(Remaining)};
timer(short) ->
    Ref = erlang:start_timer(50, self(), x),
    _ = erlang:cancel_timer(Ref),
    is_reference(Ref);
timer(cancel_twice) ->
    Ref = erlang:start_timer(10000, self(), x),
    Remaining = erlang:cancel_timer(Ref),
    {is_integer(Remaining) andalso Remaining >= 0 andalso Remaining =< 10000,
     erlang:cancel_timer(Ref)};
timer(read_then_cancel) ->
    Ref = erlang:start_timer(10000, self(), x),
    Remaining = erlang:read_timer(Ref),
    _ = erlang:cancel_timer(Ref),
    {is_integer(Remaining) andalso Remaining >= 0 andalso Remaining =< 10000,
     erlang:read_timer(Ref)};
timer(unknown_ref) ->
    Ref = make_ref(),
    {erlang:cancel_timer(Ref), erlang:read_timer(Ref)}.

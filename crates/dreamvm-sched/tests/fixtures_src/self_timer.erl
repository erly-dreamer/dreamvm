%% Compiled with the mise.toml-pinned OTP 29.0.5:
%% erlc +deterministic -o tests/fixtures_src tests/fixtures_src/self_timer.erl
%% erl +S 1 -noshell -pa tests/fixtures_src -eval
%% 'ok=self_timer:basic(),ok=self_timer:suspension(),ok=self_timer:batch(),halt().'
-module(self_timer).
-export([arm_only/0, start_only/0, start4_only/0, send4_only/0,
         basic/0, suspension/0, batch/0]).

arm_only() -> erlang:send_after(60000, self(), unused).
start_only() -> erlang:start_timer(60000, self(), unused).
start4_only() -> erlang:start_timer(60000, self(), unused, [{abs, false}]).
send4_only() -> erlang:send_after(60000, self(), unused, [{abs, false}]).

basic() ->
    R1 = erlang:start_timer(0, self(), {wrapped, [1, 2]}),
    receive {timeout, R1, {wrapped, [1, 2]}} -> ok end,
    R2 = erlang:start_timer(0, self(), wrapped4, [{abs, false}]),
    receive {timeout, R2, wrapped4} -> ok end,
    R3 = erlang:send_after(0, self(), {bare, [3, 4]}),
    true = is_reference(R3),
    receive {bare, [3, 4]} -> ok end,
    R4 = erlang:send_after(0, self(), bare4, [{abs, false}]),
    true = is_reference(R4),
    receive bare4 -> ok end,
    false = erlang:read_timer(R1),
    false = erlang:cancel_timer(R3),
    ok = access(erlang:start_timer(60000, self(), cancelled)),
    ok = access(erlang:send_after(60000, self(), cancelled)),
    receive Unexpected -> error({unexpected, Unexpected}) after 0 -> ok end.

access(Ref) ->
    Remaining = erlang:read_timer(Ref),
    true = is_integer(Remaining),
    true = Remaining > 0,
    Cancelled = erlang:cancel_timer(Ref),
    true = is_integer(Cancelled),
    true = Cancelled > 0,
    false = erlang:read_timer(Ref),
    false = erlang:cancel_timer(Ref),
    ok.

suspension() ->
    %% Both timers belong to this executing recipient, before a peer suspends
    %% it. Their original refs become inaccessible during timer custody.
    Wrapped = erlang:start_timer(200, self(), wrapped),
    Bare = erlang:send_after(200, self(), bare),
    Parent = self(),
    spawn(fun() ->
        true = erlang:suspend_process(Parent),
        false = erlang:read_timer(Wrapped),
        false = erlang:cancel_timer(Wrapped),
        false = erlang:read_timer(Bare),
        false = erlang:cancel_timer(Bare),
        %% Stay held beyond the original deadlines. Resume must restore the
        %% saved remainder and retain the public ref in the wrapped payload.
        receive after 250 -> ok end,
        true = erlang:resume_process(Parent),
        Parent ! resumed
    end),
    receive resumed -> ok end,
    receive {timeout, Wrapped, wrapped} -> ok end,
    receive bare -> ok end,
    false = erlang:read_timer(Wrapped),
    receive Unexpected -> error({unexpected, Unexpected}) after 0 -> ok end.

batch() ->
    Refs = arm(2000, []),
    {Cancelled, Kept} = cancel_half(Refs, 0, []),
    1000 = Cancelled,
    1000 = collect(Kept, 0),
    receive Unexpected -> error({unexpected, Unexpected}) after 0 -> ok end.

arm(0, Refs) -> Refs;
arm(N, Refs) ->
    Ref = case N rem 4 < 2 of
        true -> erlang:start_timer(1000, self(), N);
        false -> erlang:send_after(1000, self(), {bare, N})
    end,
    arm(N - 1, [{Ref, N} | Refs]).

cancel_half([], Cancelled, Kept) -> {Cancelled, Kept};
cancel_half([{Ref, _N}, Keep | Rest], Cancelled, Kept) ->
    Remaining = erlang:cancel_timer(Ref),
    true = is_integer(Remaining),
    cancel_half(Rest, Cancelled + 1, [Keep | Kept]).

collect([], Count) -> Count;
collect([{Ref, N} | Rest], Count) ->
    receive
        {timeout, Ref, N} -> collect(Rest, Count + 1);
        {bare, N} -> collect(Rest, Count + 1)
    end.

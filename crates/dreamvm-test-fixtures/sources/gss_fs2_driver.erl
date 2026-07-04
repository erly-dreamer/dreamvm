-module(gss_fs2_driver).
-export([run/0, capture/0]).

run() ->
    {ok, Pid} = gss_fs2_worker:start_link(),
    #{secret := "TOPSECRET", n := 1} = sys:get_state(Pid),
    #{secret := "TOPSECRET", n := 2} = sys:replace_state(Pid, fun(S) -> S#{n => 2} end),
    #{n := 2} = sys:get_state(Pid),
    {status, P, {module, gen_server}, Items} = sys:get_status(Pid),
    true = (P =:= Pid),
    [_PDict, running, _Parent, _Dbg, Misc] = Items,
    ReportedState = find_state(Misc),
    'GONE' = maps:get(secret, ReportedState),
    2 = maps:get(n, ReportedState),
    ok = gen_server:stop(Pid),
    pass.

find_state([{data, KVs} | Rest]) ->
    case lists:keyfind("State", 1, KVs) of
        {"State", FormattedState} -> FormattedState;
        false -> find_state(Rest)
    end;
find_state([_ | Rest]) ->
    find_state(Rest).

%% Print the raw get_status Misc so we can eyeball the OTP ground-truth shape.
capture() ->
    {ok, Pid} = gss_fs2_worker:start_link(),
    _ = sys:replace_state(Pid, fun(S) -> S#{n => 2} end),
    St = sys:get_status(Pid),
    io:format("~p~n", [St]),
    gen_server:stop(Pid).

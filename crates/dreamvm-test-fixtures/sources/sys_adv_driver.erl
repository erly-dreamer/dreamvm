%% sys ADVANCED introspection differential driver (vs OTP 29.0.1).
%%
%% The R2 sys-chain probe already proves get_status / suspend / change_code /
%% resume / get_state over the release-handler path. This driver covers the
%% remaining `sys` introspection surface that Phoenix / OTP lean on but that
%% the R2 chain does not exercise:
%%
%%   1. sys:replace_state/2  -- apply a state-transform fun in the server's
%%      own context and round-trip the result (returns the NEW state).
%%   2. sys:statistics/2,3   -- enable, run work, read the stats proplist
%%      (reductions is an integer), then disable.
%%   3. sys:log/2,3          -- enable the debug ring buffer, run work, read
%%      the captured log list, then disable.
%%   4. sys:get_state/2      -- the timeout form returns the same state.
%%   5. sys:get_status/2     -- the timeout form returns the exact 5-element
%%      {status, Pid, {module, Mod}, [PDict, SysState, Parent, Dbg, Misc]}.
%%   6. sys:no_debug/1       -- clears debug options, returns ok.
%%
%% All of this rides DREAM's substrate: the {system, From, Msg} round-trip
%% (gen:call monitor + selective receive + gen:reply) and the per-process
%% sys debug record. DREAM ships none of sys.beam / gen.beam -- those load
%% from the OTP code path; this driver is the conformance proof.
%%
%% run/0 returns `ok` on full success; any divergence is a badmatch crash
%% naming the failed assertion (same self-asserting style as the R2 driver).
-module(sys_adv_driver).
-export([run/0]).

run() ->
    {ok, P} = gen_server:start(sys_adv_srv, [], []),

    %% (1) replace_state: transform the integer counter (init -> 1) by +100.
    1 = sys:get_state(P),
    101 = sys:replace_state(P, fun(S) -> S + 100 end),
    101 = sys:get_state(P),

    %% (2) statistics: enable -> two pings -> read -> disable.
    ok = sys:statistics(P, true),
    pong = gen_server:call(P, ping),
    pong = gen_server:call(P, ping),
    {ok, Stats} = sys:statistics(P, get),
    true = is_integer(proplists:get_value(reductions, Stats)),
    ok = sys:statistics(P, false),

    %% (3) log: enable ring buffer -> one ping -> read list -> disable.
    ok = sys:log(P, true),
    pong = gen_server:call(P, ping),
    {ok, Log} = sys:log(P, get),
    true = is_list(Log),
    ok = sys:log(P, false),

    %% (4) get_state/2 timeout form: state is now 104 (1 + 100 + 3 pings).
    104 = sys:get_state(P, 1000),

    %% (5) get_status/2 timeout form: exact 5-element running shape.
    {status, P, {module, _Mod}, [_PD, running, _Par, _Dbg, _Misc]} =
        sys:get_status(P, 1000),

    %% (6) no_debug clears debug options.
    ok = sys:no_debug(P),

    ok = gen_server:stop(P),
    ok.

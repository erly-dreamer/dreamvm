%% BEAM-side contract for a Rust raw gen_server (`ServiceSpec::gen_server`).
%%
%% The host-runtime test starts the Rust service under Name; this bytecode
%% drives it only through stock OTP `gen_server` and `sys` calls.
-module(raw_gen_server_contract).
-export([run/1]).

run(Name) ->
    %% init_continue has run before the first call.
    Get0 = gen_server:call(Name, get),
    ok = gen_server:cast(Name, {add, 2}),
    Get1 = gen_server:call(Name, get),
    %% A suspended server defers ordinary messages until resume.
    ok = sys:suspend(Name),
    {status, Pid, {module, gen_server}, [_PDict, suspended, _Parent, _Debug, _Misc]} =
        sys:get_status(Name),
    true = is_pid(Pid),
    ok = gen_server:cast(Name, {add, 1}),
    ok = sys:resume(Name),
    Get2 = gen_server:call(Name, get),
    %% A reply with a receive timeout delivers `timeout` to handle_info.
    armed = gen_server:call(Name, arm_timeout),
    timer:sleep(100),
    TimedOut = gen_server:call(Name, timed_out),
    %% {stop, Reason, Reply, State} keeps the full exit reason.
    Ref = erlang:monitor(process, Name),
    stopped = gen_server:call(Name, stop),
    Down = receive
               {'DOWN', Ref, process, _, Reason} -> Reason
           after 1000 -> no_down
           end,
    {Get0, Get1, Get2, TimedOut, Down}.

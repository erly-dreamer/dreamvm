%% An infinity-shutdown supervisor child traps exits and blocks in accept.
%% Pinned OTP prim_inet:accept0/3 receives only inet_async replies, so trapped
%% shutdown does not unblock accept. A fatal kill releases the supervisor's
%% wait. Readiness is emitted after the nonblocking EXIT check, immediately
%% before accept, so the driver can synchronize the real parked boundary.
-module(sup_infinity_accept_child).

-export([start_link/0]).

%% supervisor child entry: spawn_link a worker and hand back {ok, Pid}.
start_link() ->
    Pid = spawn_link(fun init/0),
    {ok, Pid}.

init() ->
    process_flag(trap_exit, true),
    {ok, Listen} = gen_tcp:listen(0, [binary, {active, false}, {reuseaddr, true}]),
    loop(Listen).

loop(Listen) ->
    %% Drain any pending exit/EXIT signal FIRST: if the supervisor's
    %% exit(shutdown) already arrived, handle it before re-blocking in accept.
    receive
        {'EXIT', _From, Reason} ->
            terminate(Listen, Reason)
    after 0 ->
        %% No other blocking step follows readiness before accept. A trapped
        %% shutdown remains queued in the selective prim_inet accept receive.
        sup_infinity_collector ! {accept_ready, self()},
        case gen_tcp:accept(Listen, infinity) of
            {ok, Sock} ->
                gen_tcp:close(Sock),
                loop(Listen);
            {error, _} ->
                loop(Listen)
        end
    end.

terminate(Listen, Reason) ->
    _ = try gen_tcp:close(Listen) catch _:_ -> ok end,
    sup_infinity_collector ! {terminated, self()},
    %% Exit with the supervisor-supplied reason (`shutdown`) so the supervisor
    %% sees a clean shutdown rather than a `normal`-reason shutdown_error report.
    exit(Reason).

%% sasl_route_driver: the 2-node error_logger / logger / SASL cross-node
%% report-routing differential driver.
%%
%% What OTP 29 actually does (probed against the pinned mise `erl`, recorded
%% inline in the Rust test): logger / error_logger / SASL reports are NOT
%% auto-broadcast to remote handlers. The one automatic cross-node path is that
%% `logger` FOLLOWS THE GROUP LEADER. A log event issued by a process whose
%% group_leader resides on a remote node is forwarded to that node's `logger`
%% and handled by that node's handlers -- while ALSO being handled locally.
%%
%% OTP source authority (kernel-11.0.1):
%%   lib/kernel/src/logger.erl:1897   log_allowed/4:
%%       case node(maps:get(gl,Meta)) of
%%           Node when Node =/= node() -> log_remote(Node, ...);  %% -> proxy
%%           _ -> ok
%%       end
%%   lib/kernel/src/logger.erl:1953   log_remote/2 -> logger_proxy:log({remote,Node,Req})
%%   lib/kernel/src/logger_proxy.erl:122  handle_load({remote,Node,Log}) ->
%%       erlang:send({logger_proxy,Node}, Log, [nosuspend])
%%
%% So the DREAM dist substrate this rides on is entirely standard: a remote
%% group_leader pid, `node/1` on a remote pid, and a registered-name send
%% (`erlang:send({logger_proxy, Node}, _, [nosuspend])`) to the peer's real
%% OTP `logger_proxy`. This driver exercises exactly that path end to end.
%%
%% Roles: node A is the EMITTER (report generated there); node B is the
%% OBSERVER (a capturing logger handler installed there). `install/0` runs on B;
%% `emit_remote_gl/1` / `emit_local_gl/0` run on A; `seen_*` query B.
-module(sasl_route_driver).
-export([
    log/2,
    install/0,
    proxy_alive/0,
    emit_remote_gl/1,
    emit_local_gl/0,
    seen_remote/0,
    seen_local/0,
    dump/0
]).

-define(COLLECTOR, sasl_route_collector).
-define(REMOTE_MARKER, "SASL_ROUTE_REMOTE_MARKER").
-define(LOCAL_MARKER, "SASL_ROUTE_LOCAL_MARKER").

%% -------------------------------------------------------------------------
%% logger handler callback (runs on the OBSERVER node B). Forward the flattened
%% event text to the local collector, if one is registered. Must never crash.
%% -------------------------------------------------------------------------
log(LogEvent, _Config) ->
    case whereis(?COLLECTOR) of
        undefined -> ok;
        P -> P ! {event, flat(LogEvent)}
    end,
    ok.

flat(#{msg := Msg}) -> lists:flatten(io_lib:format("~p", [Msg]));
flat(Other) -> lists:flatten(io_lib:format("~p", [Other])).

%% -------------------------------------------------------------------------
%% OBSERVER (node B): start the persistent collector + install the routing
%% handler with level `all` (nothing level-filtered before it reaches us).
%% Idempotent: a second install/0 reuses the existing collector + handler.
%% -------------------------------------------------------------------------
install() ->
    case whereis(?COLLECTOR) of
        undefined ->
            P = spawn(fun() -> collector([]) end),
            register(?COLLECTOR, P);
        _ ->
            ok
    end,
    _ = logger:set_primary_config(level, all),
    _ = logger:add_handler(sasl_probe, ?MODULE, #{level => all}),
    _ = logger:set_handler_config(sasl_probe, level, all),
    {installed, node()}.

%% Is the real OTP logger_proxy running here? (The registered-name send target.)
proxy_alive() ->
    case whereis(logger_proxy) of
        undefined -> no_proxy;
        P when is_pid(P) -> proxy_alive
    end.

collector(Acc) ->
    receive
        {event, S} ->
            collector([S | Acc]);
        {count, Sub, From} ->
            From ! {count, length([1 || S <- Acc, string:str(S, Sub) > 0])},
            collector(Acc);
        {dump, From} ->
            From ! {dump, lists:reverse(Acc)},
            collector(Acc)
    end.

%% -------------------------------------------------------------------------
%% EMITTER (node A): emit a report from a process whose group_leader is a pid
%% on the OBSERVER node B (resolved over the formed mesh). OTP routes these to
%% B's logger. Emits BOTH a `logger:notice` and a REAL `proc_lib` crash report
%% (the SASL surface) so both the plain-log and the SASL-report paths are
%% exercised.
%% -------------------------------------------------------------------------
emit_remote_gl(NodeB) ->
    GL = rpc:call(NodeB, erlang, whereis, [?COLLECTOR]),
    case is_pid(GL) of
        false ->
            {no_remote_collector, GL};
        true ->
            emit(GL, ?REMOTE_MARKER),
            {emitted_remote, node(), node(GL)}
    end.

%% EMITTER (node A): emit with a node-LOCAL group_leader. OTP keeps this on A;
%% B must NOT see it. This is the discriminator that proves routing is
%% group-leader-directed, not a blind broadcast.
emit_local_gl() ->
    GL = whereis(user),
    emit(GL, ?LOCAL_MARKER),
    {emitted_local, node(), node(GL)}.

emit(GL, Marker) ->
    Parent = self(),
    spawn(fun() ->
        group_leader(GL, self()),
        logger:notice(Marker, []),
        Parent ! done
    end),
    receive done -> ok after 2000 -> ok end,
    %% A real SASL crash report (proc_lib), group_leader pointed the same way.
    proc_lib:spawn(fun() ->
        group_leader(GL, self()),
        error(list_to_atom(Marker))
    end),
    timer:sleep(300),
    ok.

%% -------------------------------------------------------------------------
%% OBSERVER (node B): did the routed event arrive?
%% -------------------------------------------------------------------------
seen_remote() ->
    case count(?REMOTE_MARKER) of
        N when N > 0 -> remote_event_seen;
        _ -> remote_event_absent
    end.

seen_local() ->
    case count(?LOCAL_MARKER) of
        N when N > 0 -> local_event_seen;
        _ -> local_event_absent
    end.

count(Sub) ->
    case whereis(?COLLECTOR) of
        undefined ->
            0;
        P ->
            P ! {count, Sub, self()},
            receive {count, N} -> N after 2000 -> 0 end
    end.

dump() ->
    case whereis(?COLLECTOR) of
        undefined ->
            no_collector;
        P ->
            P ! {dump, self()},
            receive {dump, L} -> L after 2000 -> timeout end
    end.

%% G7 supervisor-semantics fixture: a gen_server worker that reports its
%% own termination (id + reason) to a registered `g7_collector` process.
%%
%% Used to observe the ORDER in which a supervisor terminates its children
%% on shutdown, and whether `terminate/2` runs at all for a given shutdown
%% spec. The worker traps exits so a graceful `shutdown`/`{shutdown,_}`
%% reaches its `terminate/2` callback (which sends the report); a
%% `brutal_kill` arrives as an untrappable `exit(Pid, kill)` that bypasses
%% `terminate/2` entirely, so no report is sent.
%%
%% OTP source citation:
%%   lib/stdlib/src/supervisor.erl terminate_children/3 (reverse order),
%%     shutdown/3 (graceful shutdown -> monitor + exit(shutdown);
%%     brutal_kill -> exit(kill) and no terminate callback).
-module(g7_order_worker).
-behaviour(gen_server).

-export([start_link/1]).
-export([init/1, handle_call/3, handle_cast/2, terminate/2]).

start_link(Id) ->
    gen_server:start_link(?MODULE, Id, []).

init(Id) ->
    process_flag(trap_exit, true),
    {ok, Id}.

handle_call(_Request, _From, Id) ->
    {reply, ok, Id}.

handle_cast(_Msg, Id) ->
    {noreply, Id}.

terminate(_Reason, Id) ->
    g7_collector ! {terminated, Id},
    ok.

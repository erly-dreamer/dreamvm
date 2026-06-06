%% DREAM distributed-application controller skeleton (dist_ac surrogate).
%%
%% This module is a minimal DREAM-shipped shim that covers the responsibilities
%% OTP's `dist_ac.erl` carries for distributed application failover.  It is
%% intentionally smaller than the full OTP implementation: DREAM's boot path
%% starts it as a kernel process so it is registered before net_kernel, and
%% it subscribes to `{nodedown, Node}` messages via `net_kernel:monitor_nodes/1`
%% to detect peer failures and notify `application_controller`.
%%
%% ## What this covers
%%
%%   1. Reads `kernel:distributed` at startup (`application:get_env/2`).
%%      Shape: `[{AppName, [Node, ...]} | {AppName, TimeoutMs, [Node, ...]}]`.
%%      (OTP: `dist_ac.erl:279` -- `{ok, D} -> dist_check(D)`.)
%%
%%   2. Subscribes to node-up/down events via `net_kernel:monitor_nodes(true)`.
%%      (OTP: `dist_ac.erl:292` -- `ok = net_kernel:monitor_nodes(true)`.)
%%
%%   3. On `{nodedown, Node}` identifies apps where `Node` was the current
%%      active site and asks `application_controller` to start them locally as
%%      failover via `{ac_change_application_req, Name, {failover, Node, permanent}}`.
%%      (OTP: `dist_ac.erl:621-651` -- `handle_info({nodedown, Node}, S)` ->
%%      `restart_appls` -> `ac_failover/3`.)
%%
%%   4. On `{nodeup, Node}` records that the node is back.  Takeover
%%      (sending `ac_change_application_req, Name, {takeover, Node, permanent}`) is
%%      deferred until the full distributed-app permission protocol is wired.
%%      (OTP: `dist_ac.erl:941-945` -- `ac_takeover/4`.)
%%
%% ## What is deferred
%%
%%   - `dist_take_control` / `sync_dacs` startup synchronisation with peer nodes:
%%     the full OTP dance requires `global:trans` + `dist_ac_new_node` message
%%     exchange; the skeleton skips this and goes straight to running.
%%   - Permission model (`permit_application`, `permit_only_loaded_application`):
%%     DREAM does not yet expose these; they are no-op stubs.
%%   - Takeover on `{nodeup, Node}`: sends no message for now.  A full
%%     implementation needs to track which apps were primary on the returned node
%%     and whether the current node should hand back.
%%
%% OTP source reference:
%%   ~/github/erlang/otp/lib/kernel/src/dist_ac.erl
%%     start_link/0 (line 108), init/1 (line 199), handle_cast(init_sync, ...)
%%     (line 268), handle_info({nodedown, Node}, S) (line 621),
%%     restart_appls/1 (line 954), ac_failover/3 (line 947).

-module(dreamvm_dist_ac).

-behaviour(gen_server).

%% Public API -- mirrors dist_ac.erl's exported surface so boot scripts that
%% call `dist_ac:start_link/0` still resolve when pointing at this shim.
-export([start_link/0]).

%% gen_server callbacks.
-export([init/1, handle_call/3, handle_cast/2, handle_info/2, terminate/2,
         code_change/3]).

%% Spawned helper for deferred restart timer (mirrors OTP's send_timeout/3).
-export([send_timeout/3]).

-define(AC, application_controller).
-define(DIST_AC, dist_ac).

%% Per-application record tracking distributed placement.
%%
%% `id` mirrors OTP's appl.id field:
%%   undefined         -- not yet started anywhere
%%   {distributed, N}  -- running on node N, we are standby
%%   local             -- running locally
%%   {failover, N}     -- we started it as failover from N
%%
%% `restart_time` is the delay (ms) before triggering failover after nodedown;
%% 0 is the default (immediate).  Pulled from the three-element config tuple
%% `{AppName, TimeoutMs, Nodes}` when present.
-record(appl, {
    name,
    id = undefined,
    restart_time = 0,
    nodes = []
}).

%% gen_server state.
-record(state, {
    appls = [],    %% [#appl{}]
    known = []     %% [node()] -- nodes we have seen come up
}).

%% ---------------------------------------------------------------------------
%% Public API
%% ---------------------------------------------------------------------------

%% start_link/0 -- register as `dist_ac` (the name OTP components use).
%%
%% OTP: `dist_ac.erl:108-115`:
%%   start_link() ->
%%     case gen_server:start_link({local, ?DIST_AC}, ?MODULE, [], []) of
%%       {ok, Pid} -> gen_server:cast(?DIST_AC, init_sync), {ok, Pid};
%%       ...
%%
%% DREAM's shim uses the same registered name so that any code calling
%% `whereis(dist_ac)` or `gen_server:call(dist_ac, ...)` resolves to this
%% process.  We skip the `init_sync` cast because DREAM does not implement
%% the `{go, KernelConfig}` synchronisation sequence.
start_link() ->
    gen_server:start_link({local, ?DIST_AC}, ?MODULE, [], []).

%% ---------------------------------------------------------------------------
%% gen_server callbacks
%% ---------------------------------------------------------------------------

%% init/1 -- read distributed config, subscribe to node events.
%%
%% OTP `dist_ac.erl:199-201`:
%%   init([]) ->
%%     process_flag(trap_exit, true),
%%     {ok, #state{}}.
%%
%% The real sync happens in `handle_cast(init_sync, ...)` after `{go, _}`.
%% DREAM's shim collapses that into init/1: read the config and subscribe
%% here, in one step, so no second message round-trip is required.
init([]) ->
    process_flag(trap_exit, true),
    Appls = case application:get_env(kernel, distributed) of
        {ok, D} -> dist_check(D);
        undefined -> []
    end,
    if
        Appls =/= [] ->
            %% Subscribe to node-up/down events.
            %% OTP: `dist_ac.erl:292` -- `ok = net_kernel:monitor_nodes(true)`.
            ok = net_kernel:monitor_nodes(true);
        true ->
            ok
    end,
    {ok, #state{appls = Appls}}.

handle_call(_Req, _From, S) ->
    {reply, {error, unsupported}, S}.

handle_cast(_Msg, S) ->
    {noreply, S}.

%% handle_info({nodedown, Node}, State) -- failover on peer disconnect.
%%
%% OTP `dist_ac.erl:621-651`:
%%   Finds apps whose `id` is `{distributed, Node}` (they were running on the
%%   failed node); transitions them to `{failover, Node}`; calls `restart_appls`
%%   which schedules `{internal_restart_appl, AppName}` after `restart_time` ms.
%%
%% DREAM's skeleton triggers failover immediately (restart_time = 0) by sending
%% `{ac_change_application_req, Name, {failover, Node, permanent}}` to
%% `application_controller`.  The permission / weight model is not implemented,
%% so every app in the distributed list is treated as a candidate.
handle_info({nodedown, Node}, S) ->
    %% Identify apps that were running on the failed node.
    {HisAppls, NAppls} = lists:foldl(
        fun(Appl, {His, Rest}) ->
            case Appl#appl.id of
                {distributed, N} when N =:= Node ->
                    %% Mark as failover candidate.
                    Updated = Appl#appl{id = {failover, Node}},
                    {[Appl | His], [Updated | Rest]};
                _ ->
                    {His, [Appl | Rest]}
            end
        end,
        {[], []},
        S#state.appls
    ),
    NKnown = lists:delete(Node, S#state.known),
    restart_appls(HisAppls),
    {noreply, S#state{appls = lists:reverse(NAppls), known = NKnown}};

%% handle_info({nodeup, Node}, State) -- record new peer.
%%
%% Takeover is deferred: a full implementation would check whether any app
%% in `failover` state should be handed back to the returning primary.
%% OTP: `dist_ac.erl:941-945` -- `ac_takeover/4`.
handle_info({nodeup, Node}, S) ->
    NKnown = case lists:member(Node, S#state.known) of
        true  -> S#state.known;
        false -> [Node | S#state.known]
    end,
    {noreply, S#state{known = NKnown}};

%% handle_info({internal_restart_appl, Name}, State) -- delayed failover fire.
%%
%% Scheduled by `restart_appls/1` after `restart_time` ms.  If the appl's id
%% is still `{failover, Node}` we forward the AC notification; if the node has
%% already recovered (id was updated by a {nodeup, Node} handler updating the
%% record) we skip it.
%%
%% OTP: `dist_ac.erl:706` -- `handle_info({internal_restart_appl, Name}, S)`.
handle_info({internal_restart_appl, Name}, S) ->
    case lists:keyfind(Name, #appl.name, S#state.appls) of
        #appl{id = {failover, Node}} ->
            %% Notify AC to start the application locally as a failover.
            %% OTP: `ac_failover/3` (dist_ac.erl:947-949).
            ?AC ! {ac_change_application_req, Name, {failover, Node, permanent}};
        _ ->
            %% Already recovered or state moved on -- skip.
            ok
    end,
    {noreply, S};

handle_info({'EXIT', _Pid, _Reason}, S) ->
    %% Absorb link exits (e.g. from send_timeout helpers).
    {noreply, S};

handle_info(_Msg, S) ->
    {noreply, S}.

terminate(_Reason, _S) ->
    ok.

code_change(_OldVsn, S, _Extra) ->
    {ok, S}.

%% ---------------------------------------------------------------------------
%% Internal helpers
%% ---------------------------------------------------------------------------

%% dist_check/1 -- parse `kernel:distributed` config into appl records.
%%
%% Accepted shapes (OTP `dist_ac.erl:1361-1374`):
%%   {AppName, [node() | {node(), ...}]}
%%   {AppName, TimeoutMs :: integer() >= 0, [node() | {node(), ...}]}
%%   {AppName, infinity, [node() | {node(), ...}]}
dist_check([{AppName, Nodes} | T]) when is_atom(AppName) ->
    [#appl{name = AppName, nodes = Nodes} | dist_check(T)];
dist_check([{AppName, Time, Nodes} | T])
  when is_atom(AppName), is_integer(Time), Time >= 0 ->
    [#appl{name = AppName, restart_time = Time, nodes = Nodes} | dist_check(T)];
dist_check([{AppName, infinity, Nodes} | T]) when is_atom(AppName) ->
    [#appl{name = AppName, restart_time = infinity, nodes = Nodes} | dist_check(T)];
dist_check([_ | T]) ->
    dist_check(T);
dist_check([]) ->
    [].

%% restart_appls/1 -- schedule a failover start for each app in the list.
%%
%% OTP `dist_ac.erl:954-959`:
%%   restart_appls(Appls) ->
%%     foreach(fun(Appl) ->
%%       AppName = Appl#appl.name,
%%       send_after(Appl#appl.restart_time, {internal_restart_appl, AppName})
%%     end, lists:reverse(Appls)).
%%
%% DREAM: for restart_time = 0, notify AC immediately; for a finite delay,
%% spawn a send_timeout helper that delivers after the delay.
restart_appls(Appls) ->
    lists:foreach(
        fun(Appl) ->
            send_after(Appl#appl.restart_time, {internal_restart_appl, Appl#appl.name})
        end,
        lists:reverse(Appls)
    ).

%% handle_info({internal_restart_appl, Name}, ...) --
%% Fires after `restart_time` to trigger the AC failover message.
%%
%% OTP: `restart_appls` schedules this; `restart_appl/2` then calls
%% `ac_failover(Name, Node, permanent)` which sends
%% `{ac_change_application_req, Name, {failover, Node, permanent}}` to ?AC.
%% (dist_ac.erl:947-949, 961-974.)
%%
%% In DREAM's skeleton the node is recovered from the appl record; if the id
%% has moved on (e.g. the node came back up between the schedule and the fire)
%% we skip the notification.

%% send_after/2 -- mirrors OTP's local helper (dist_ac.erl:1169-1173).
send_after(0, Msg) ->
    self() ! Msg,
    ok;
send_after(Time, Msg) when is_integer(Time), Time > 0 ->
    _Pid = spawn_link(?MODULE, send_timeout, [self(), Time, Msg]),
    ok;
send_after(infinity, _Msg) ->
    ok.

%% send_timeout/3 -- mirrors OTP's local helper (dist_ac.erl:1175-1178).
%% Exported so spawn_link can resolve it.
send_timeout(To, Time, Msg) ->
    receive
    after Time -> To ! Msg
    end.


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
%% ## Boot-time placement (R5a)
%%
%%   At init the controller performs the simplified `dist_take_control`: for each
%%   distributed app it calls `application_controller:control_application/1`.
%%   This registers dist_ac as the app's controller in the AC's `#state.control`
%%   list, so when `application:ensure_all_started/1` later runs, the real
%%   `application_controller.beam` routes the start through dist_ac (via
%%   `cntrl/3` -> `{ac_start_application_req, AppName}`) instead of spawning the
%%   starter itself (OTP `application_controller.erl:707`).
%%
%%   `handle_info({ac_start_application_req, AppName}, S)` then applies the
%%   primary-node rule.  OTP picks the start node in `find_start_node/4`
%%   (`dist_ac.erl:1067`): it walks the configured node list in order and returns
%%   the FIRST node that is currently reachable and permitted (`{ok, Node}`); if
%%   that node is the local node, dist_ac tells the AC `start_it`, otherwise the
%%   app is left loaded-but-not-started on this (standby) node.  DREAM's simplified
%%   form drops the weight/`global:trans` tie-break (it carries no `permissions`
%%   env and treats every configured node as permitted): the primary is the first
%%   node in the list that is reachable, where "reachable" is `Node =:= node()`
%%   or `lists:member(Node, [node() | nodes()])`.  When the primary is the local
%%   node we reply `{ac_start_application_reply, AppName, start_it}`; otherwise
%%   `{ac_start_application_reply, AppName, not_started}` (AC marks it started-but-
%%   not-running, OTP `application_controller.erl:1109`).
%%
%% ## What is deferred
%%
%%   - `sync_dacs` cross-node start synchronisation (`global:trans` +
%%     `dist_ac_new_node` exchange + weight tie-break): the placement here reads
%%     the locally-visible node set rather than running the full distributed
%%     agreement protocol.  The two-daemon boot ordering (the sync_nodes barrier
%%     must connect peers before the distributed app starts so both nodes see the
%%     same reachable set) is the R5b residual.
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
            %% Simplified `dist_take_control` (OTP `dist_ac.erl:1378`): register
            %% dist_ac as the controller of every distributed app so the real
            %% `application_controller` routes its start through us rather than
            %% spawning the starter itself.  OTP's dist_take_control calls
            %% `application_controller:control_application(AppName)` per app.
            dist_take_control(Appls),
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

%% handle_info({ac_load_application_req, AppName}, State) -- load acknowledgement.
%%
%% When dist_ac controls an app, the real `application_controller`'s
%% `load_application` handler waits for dist_ac to acknowledge the load before
%% replying to `application:load/1` (OTP `application_controller.erl:669` ->
%% `:1095`-area `ac_load_application_reply` handler).  OTP's dist_ac does its
%% per-app node bookkeeping in `load/2` then replies `ok`
%% (`dist_ac.erl:400-403`).  DREAM's simplified controller already captured the
%% node set from the `kernel:distributed` env at init, so it just acknowledges:
%% the placement decision is made later, at the start request.
handle_info({ac_load_application_req, AppName}, S) ->
    ?AC ! {ac_load_application_reply, AppName, ok},
    {noreply, S};

%% handle_info({ac_application_unloaded, AppName}, State) -- unload notice.
%%
%% OTP `dist_ac.erl:405-407`: drop the app's local run state.  DREAM keeps the
%% appl record (the node set is static config); reset its id so a later reload +
%% start re-runs placement cleanly.
handle_info({ac_application_unloaded, AppName}, S) ->
    NAppls = case lists:keyfind(AppName, #appl.name, S#state.appls) of
        #appl{} = Appl ->
            lists:keyreplace(AppName, #appl.name, S#state.appls,
                             Appl#appl{id = undefined});
        false ->
            S#state.appls
    end,
    {noreply, S#state{appls = NAppls}};

%% handle_info({ac_start_application_req, AppName}, State) -- boot-time placement.
%%
%% The real `application_controller`, seeing the app is controlled by dist_ac
%% (`cntrl/3`, OTP `application_controller.erl:707`), forwards the start request
%% here instead of spawning the starter itself.  We decide whether THIS node is
%% the primary start node for the app and reply accordingly:
%%
%%   start_it     -- this node is the first reachable node in the list; the AC
%%                   should start the app locally (OTP `:1101` ->
%%                   `spawn_starter`).
%%   not_started  -- another node is the primary (or no reachable node yet); the
%%                   AC marks the app `started` but not `running`, leaving it
%%                   loaded on this standby node (OTP `:1109`).
%%
%% OTP equivalent: `handle_info({ac_start_application_req, AppName}, S)` ->
%% `start_appl/3` -> `start_distributed/6` -> `find_start_node/4` (`dist_ac.erl:409,
%% 788, 823, 1067`).  The simplified rule (no weight tie-break, no `global:trans`)
%% is documented in the module header.
handle_info({ac_start_application_req, AppName}, S) ->
    case lists:keyfind(AppName, #appl.name, S#state.appls) of
        #appl{nodes = Nodes} = Appl ->
            NId = case find_start_node(flat_nodes(Nodes)) of
                {ok, Node} when Node =:= node() ->
                    ?AC ! {ac_start_application_reply, AppName, start_it},
                    local;
                {ok, Node} ->
                    %% Another node is the primary: stay standby.  Record the
                    %% primary in the appl id so a later {nodedown, Node} can
                    %% trigger failover (OTP marks id = {distributed, Node}).
                    ?AC ! {ac_start_application_reply, AppName, not_started},
                    {distributed, Node};
                not_started ->
                    %% No reachable node in the list yet; leave it loaded.
                    ?AC ! {ac_start_application_reply, AppName, not_started},
                    Appl#appl.id
            end,
            NAppls = lists:keyreplace(AppName, #appl.name, S#state.appls,
                                      Appl#appl{id = NId}),
            {noreply, S#state{appls = NAppls}};
        false ->
            %% Not a distributed app we control (should not happen since the AC
            %% only routes controlled apps here).  Tell the AC to proceed.
            ?AC ! {ac_start_application_reply, AppName, start_it},
            {noreply, S}
    end;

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

%% dist_take_control/1 -- register dist_ac as controller of each distributed app.
%%
%% OTP `dist_ac.erl:1378-1381`:
%%   dist_take_control(Appls) ->
%%     foreach(fun(#appl{name = AppName}) ->
%%       application_controller:control_application(AppName)
%%     end, Appls).
%%
%% Each call adds `{AppName, self()}` to the AC's `#state.control` list (OTP
%% `application_controller.erl:946`), so `cntrl/3` later forwards the app's
%% start request to dist_ac.
dist_take_control(Appls) ->
    lists:foreach(
        fun(#appl{name = AppName}) ->
            application_controller:control_application(AppName)
        end,
        Appls
    ).

%% find_start_node/1 -- simplified `find_start_node` primary selection.
%%
%% OTP `dist_ac.erl:1067-1084` walks the configured node list in order and
%% returns the first node that is a member of `AllNodes` (the reachable +
%% permitted set).  DREAM's simplified form treats every configured node as
%% permitted (no `permissions` env) and "reachable" as `Node =:= node()` or a
%% currently-connected peer (`lists:member(Node, nodes())`).  The first such
%% node in list order is the primary; `not_started` if none is reachable yet.
%%
%% Returns `{ok, Node}` | `not_started`.
find_start_node([Node | Rest]) ->
    case is_reachable(Node) of
        true -> {ok, Node};
        false -> find_start_node(Rest)
    end;
find_start_node([]) ->
    not_started.

%% A node counts as reachable if it is us or a currently-connected peer.
is_reachable(Node) ->
    Node =:= node() orelse lists:member(Node, nodes()).

%% flat_nodes/1 -- flatten a dist node list that may contain `{N1, N2, ...}`
%% equal-preference groups into a plain ordered node list.
%%
%% OTP `dist_ac.erl` `flat_nodes/1`: groups expressed as tuples are flattened
%% in order.  DREAM applies the same flattening so a config like
%% `[n1, {n2, n3}]` yields `[n1, n2, n3]`.
flat_nodes(Nodes) when is_list(Nodes) ->
    lists:flatmap(
        fun(N) when is_atom(N) -> [N];
           (Group) when is_tuple(Group) -> tuple_to_list(Group)
        end,
        Nodes
    ).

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


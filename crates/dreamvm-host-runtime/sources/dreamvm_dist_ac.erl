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
%%      active site, marks them `{failover, Node}`, and schedules
%%      `{internal_restart_appl, Name}`.  That handler RE-ELECTS over the
%%      surviving nodes (`find_start_node` minus the failed node) and only the
%%      node that elects itself sends `{ac_change_application_req, Name,
%%      {failover, Node, permanent}}` to the AC (R6a).
%%      (OTP: `dist_ac.erl:621-651` -- `handle_info({nodedown, Node}, S)` ->
%%      `restart_appls` -> `restart_appl` -> `start_distributed` ->
%%      `find_start_node` re-election -> `ac_failover/3` (`:947-949`).)
%%
%%   4. When a rejoining primary node starts the app (or explicit takeover is
%%      invoked), the primary broadcasts `{dist_ac_app_started, Primary, Name,
%%      Res}`.  The node holding the app `local` stops its copy via
%%      `{ac_change_application_req, Name, {started, Primary}}` and marks the
%%      app `{distributed, Primary}` (R6b takeover).  Healed network partitions
%%      do not hand back: dist_ac has no `{nodeup, _}` handler and ignores
%%      `{nodeup, Node}` per OTP `dist_ac.erl:708`, so both nodes keep running
%%      until explicit `application:takeover/2` or `application:permit/2` is
%%      invoked (matching OTP `dist_ac.erl:271-277`).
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
%%   `{ac_start_application_reply, AppName, {started, PrimaryNode}}` (OTP's
%%   `ac_started`, `dist_ac.erl:925`).  That records the app in the AC's
%%   `#state.running` list as `{App, {distributed, PrimaryNode}}` -- filtered out
%%   of `which_applications/0` so the standby still reports loaded-not-running,
%%   but PRESENT in `running` so the failover handler can fire later (the R6a
%%   load-bearing fix; R5b's `not_started` reply broke failover).
%%
%% ## Cross-node transaction serialisation (`global:trans`)
%%
%%   The cluster-wide lock protocol OTP's dist_ac rides -- `global:set_lock/3`,
%%   `global:del_lock/2`, `global:trans/2,3,4` -- runs on DREAM through the
%%   auto-loaded OTP `global.beam` and its `global_name_server` gen_server:
%%   `{set_lock, Id}` / `{del_lock, Id}` replicate across the cluster by
%%   `gen_server:multi_call`, contention is refused per OTP's `can_set_lock/1`
%%   (same `ResourceId` under a different `LockRequesterId` -> `false`), and a
%%   lock holder's node disappearing releases its rows on every survivor.  This
%%   controller therefore uses the real protocol rather than approximating it.
%%
%%   Three places take a lock, mirroring OTP's own discipline:
%%
%%   1. `sync_dacs` at start-up runs inside `global:trans({dist_ac, sync_dacs},
%%      Fun)` (OTP `dist_ac.erl:203-206`).  That shared requester identity is
%%      the same on every node, and `global` grants a lock immediately when the
%%      requester identity matches an existing holder, so the lock does not
%%      serialise two nodes' syncs against each other (OTP uses the same
%%      identity).  What resolves placement is the exchange the transaction
%%      performs: this node introduces itself to every peer
%%      (`{dist_ac_new_node, ...}`) and merges the peers' already-started sets,
%%      so a node joining a RUNNING system learns what is already running
%%      instead of guessing positionally.  The lock still serialises against
%%      differently-identified holders of the `dist_ac` resource, namely a
%%      takeover in flight (item 3 below) and item 2's local start lock.
%%
%%   2. `{ac_start_application_req, AppName}` takes only the LOCAL, non-blocking
%%      `global:set_lock({dist_ac, self()}, [node()], 0)` and re-sends itself
%%      after 100ms on refusal (OTP `dist_ac.erl:409-427`).  Taking the
%%      cluster-wide lock here would deadlock against a peer that holds it while
%%      calling into this gen_server (which is exactly what `takeover` does).
%%
%%   3. Explicit takeover is driven by OTP's OWN `dist_ac:takeover_application/2`
%%      (`dist_ac.erl:130-145`), which `application:takeover/2` calls
%%      (`application.erl:630`).  That real OTP function runs in the CALLER's
%%      process, waits for `ac_tab`'s `{sync_dacs, ok}` marker, asks this
%%      controller for the app's live node set, and wraps
%%      `gen_server:call(dist_ac, {takeover_application, ...})` in
%%      `global:trans({dist_ac, self()}, Fun, Nodes)`.  This controller serves
%%      the `{get_nodes, _}` and `{takeover_application, _, _}` calls that
%%      protocol makes, so the serialisation is OTP's code, not a re-implementation.
%%
%%   A commit is announced with `{dist_ac_app_started, node(), Name, Res}` to
%%   every known peer once the AC reports the app running (OTP
%%   `dist_ac.erl:521-538`).  The peer that still holds the app `local` responds
%%   by telling its AC `{started, NewNode}`, which stops its copy.  That
%%   broadcast -- not a positional guess -- is what makes a takeover a single
%%   cluster-wide handoff.
%%
%% ## What is deferred
%%
%%   - Weight tie-break (`dist_ac_weight` / `find_any_node`): only reachable
%%     through `{N1, N2}` equal-preference GROUPS in the `distributed` config.
%%     A plain ordered node list elects positionally at every node, which is
%%     what OTP's `find_start_node/5` also does for that shape.  A group config
%%     falls back to positional order over the flattened list.
%%   - Permission model (`permit_application`, `permit_only_loaded_application`):
%%     DREAM does not yet expose these; they are no-op stubs.
%%   - Partition HEAL reconciliation matches OTP (`dist_ac.erl:271-277` and
%%     `:708`): dist_ac "does _not_ handle partitioned nets". After a network
%%     partition heals, any node that ran the application during the partition
%%     continues to run it. `{nodeup, Node}` is ignored per OTP `dist_ac.erl:708`
%%     (`handle_info(_, S) -> {noreply, S}`); takeover after a healed partition
%%     requires explicit `application:takeover/2` or `application:permit/2`.
%%
%% OTP source reference (OTP `lib/kernel/src/dist_ac.erl`):
%%   start_link/0 (line 108), init/1 (line 199), handle_cast(init_sync, ...)
%%     (line 268), handle_info({nodedown, Node}, S) (line 621),
%%     restart_appls/1 (line 954), restart_appl/2 (line 961),
%%     ac_failover/3 (line 947), ac_started/3 (line 925),
%%     takeover_application/2 (line 130), ac_takeover/4 (line 941),
%%     find_start_node/4 (line 1044).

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
%% OTP's `?LOCK_ID` is `?MODULE`, i.e. the atom `dist_ac` (dist_ac.erl:48).
%% The ResourceId MUST be that atom, not this module's name: OTP's own
%% `dist_ac:takeover_application/2` locks `{dist_ac, self()}` and this
%% controller's `sync_dacs` must contend with it.
-define(LOCK_ID, dist_ac).
%% Protocol version carried in the `dist_ac_new_node` exchange, matching OTP's
%% `?vsn` (dist_ac.erl) so a DREAM node and an OTP node read each other's
%% introductions.
-define(VSN, 1).
%% How long `wait_dacs/2` waits for one peer's `dist_ac_new_node` answer.
%%
%% OTP blocks indefinitely and relies on `monitor_node/2` to deliver
%% `{nodedown, Node}` (dist_ac.erl:225-241).  Consuming nodedowns inside the
%% sync loop would swallow the failover events this controller's mailbox also
%% carries, so a bounded wait is used instead: a peer that does not answer
%% within the window simply contributes nothing to the merge and placement
%% falls back to the positional election.  That degrades to the pre-sync
%% behaviour rather than to an unsound one.
-define(SYNC_PEER_TIMEOUT, 5000).
%% How often, and how many times, to re-check whether distribution has come up
%% before running `sync_dacs`.  30s covers a sync_nodes barrier plus slack.
-define(SYNC_POLL_MS, 100).
-define(SYNC_MAX_ATTEMPTS, 300).

%% Per-application record tracking distributed placement.
%%
%% `id` mirrors OTP's appl.id field (plus a pending-takeover value):
%%   undefined         -- not yet started anywhere
%%   {distributed, N}  -- running on node N, we are standby
%%   local             -- running locally
%%   {failover, N}     failover pending after node N died; the start decision
%%                     (this node, another survivor, or still pending) is
%%                     re-elected by `internal_restart_appl`
%%   {takeover, N}     `application:takeover/2` from N is in flight; the
%%                     deferred caller is answered by our AC's
%%                     `{ac_application_run, ...}` ack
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
    known = [],    %% [node()] -- nodes we have seen come up
    %% Apps another node told us it has running, before we had a record for
    %% them.  Mirrors OTP's `#state.remote_started` (dist_ac.erl:521-560):
    %% [{node(), AppName}].
    remote_started = [],
    %% Pending `{takeover_application, ...}` callers awaiting the AC's
    %% `ac_application_run` ack.  Mirrors OTP's `#state.t_reqs`
    %% (dist_ac.erl:325-338): [{AppName, gen_server_from()}].
    t_reqs = []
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
%% process.
%%
%% The `init_sync` cast is sent exactly as OTP does, and for the same reason:
%% `init/1` must return before the cluster-wide `sync_dacs` transaction runs,
%% or `start_link/0` (and with it the whole boot instruction list) would block
%% behind a peer's lock.  DREAM has no `kernel_config` to send `{go, _}`;
%% its sync_nodes barrier is a Rust one, so the cast is the go-ahead:
%% `handle_cast(init_sync, ...)` re-arms the transaction as a self-message
%% that polls until distribution is up, keeping this process responsive to
%% other messages in the meantime.
start_link() ->
    case gen_server:start_link({local, ?DIST_AC}, ?MODULE, [], []) of
        {ok, Pid} ->
            gen_server:cast(?DIST_AC, init_sync),
            {ok, Pid};
        Else ->
            Else
    end.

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

%% handle_call({get_nodes, AppName}, ...) -- the app's live configured nodes.
%%
%% OTP `dist_ac.erl:391-394`: the intersection of the app's flattened node list
%% with the nodes this controller currently knows are up.  OTP's own
%% `takeover_application/2` calls this to decide which nodes the `global:trans`
%% must lock, so the answer must be a real live-node set: locking a node that
%% is down would abort every takeover, and omitting a live one would let two
%% takeovers commit at once.
handle_call({get_nodes, AppName}, _From, S) ->
    Alive = [N || N <- app_nodes(AppName, S), N =:= node() orelse
                      lists:member(N, S#state.known)],
    {reply, Alive, S};

handle_call(get_known_nodes, _From, S) ->
    {reply, S#state.known, S};

%% handle_call({takeover_application, AppName, RestartType}, From, S) --
%% the explicit `application:takeover/2` commit.
%%
%% Reached ONLY from OTP's real `dist_ac:takeover_application/2`
%% (`dist_ac.erl:130-145`), which already holds the cluster-wide
%% `global:trans({dist_ac, self()}, ..., Nodes)` around this call.  This
%% controller therefore performs the state transition without taking a lock of
%% its own -- taking one here would deadlock against the caller's.
%%
%% OTP `dist_ac.erl:325-338`: only an app currently held `{distributed, Node}`
%% can be taken over.  The AC is told `{takeover, Node, RestartType}` and the
%% reply is DEFERRED until the AC answers `{ac_application_run, AppName, Res}`,
%% so `application:takeover/2` does not return before the app is actually
%% running here.  Holding the reply also holds the caller's global lock, which
%% is what keeps a second node's takeover from interleaving.
handle_call({takeover_application, AppName, RestartType}, From, S) ->
    case lists:keyfind(AppName, #appl.name, S#state.appls) of
        #appl{id = {distributed, Node}} = Appl ->
            ?AC ! {ac_change_application_req, AppName,
                   {takeover, Node, RestartType}},
            NAppls = lists:keyreplace(AppName, #appl.name, S#state.appls,
                                      Appl#appl{id = {takeover, Node}}),
            {noreply, S#state{appls = NAppls,
                              t_reqs = [{AppName, From} | S#state.t_reqs]}};
        #appl{id = local} ->
            {reply, {error, {already_running_locally, AppName}}, S};
        _ ->
            {reply, {error, {not_running_distributed, AppName}}, S}
    end;

handle_call(info, _From, S) ->
    {reply, S, S};

handle_call(_Req, _From, S) ->
    {reply, {error, unsupported}, S}.

%% handle_cast(init_sync, S) -- the cluster-wide start-up synchronisation.
%%
%% OTP `dist_ac.erl:268-299` (`handle_cast(init_sync, _S)` after `{go, _}`).
%% Everything that decides where an application runs executes under the
%% `dist_ac` global lock so it cannot interleave with an
%% `application:takeover/2` in flight.  The `{dist_ac, sync_dacs}` requester
%% identity (as in OTP) is shared by every node's sync, and `global` grants a
%% lock immediately when the requester identity matches an existing holder, so
%% the lock does not serialise two nodes' syncs against each other
%% (`dist_ac.erl:252-260` explains the ordering rule).
%%
%% `global:trans/2` defaults to `Retries = infinity`, so this waits for a
%% competing dist_ac rather than proceeding unsynchronised.  That is
%% deliberate: an aborted sync would leave this node believing it may start an
%% application another node is already running, which is precisely the
%% invariant the lock exists to protect.  A refused lock retries; it never
%% degrades into a granted-but-unsound one.
handle_cast(init_sync, S) ->
    %% Do not run the transaction from inside the cast: at this point in
    %% DREAM's boot the node is still `nonode@nohost` (see the header note).
    %% Re-arm as a self-message so the wait is interruptible and the gen_server
    %% stays responsive while distribution comes up.
    self() ! {try_sync_dacs, 0},
    {noreply, S};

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
%% handle_info({try_sync_dacs, Attempt}, S) -- run the cluster-wide start-up
%% transaction, once distribution is actually up.
%%
%% OTP gates `sync_dacs` behind the `{go, KernelConfig}` message that
%% `kernel_config` sends after every `sync_nodes` peer has been pinged, and
%% `dist_ac.erl:271-277` spells out why: dist_ac's registered name must exist
%% BEFORE distribution starts (so a peer's `introduce_me` can find it), but the
%% sync itself cannot run UNTIL distribution has started.
%%
%% DREAM has no `kernel_config` -- its sync_nodes barrier is a Rust one -- and
%% this controller is started as a pre-barrier boot instruction, so at
%% `init_sync` time `node()` is still `nonode@nohost`.  Running the transaction
%% there is not merely early, it is unsound: `global:trans/2` captures
%% `Nodes = [node() | nodes()]` ONCE, so the lock would be taken on
%% `nonode@nohost` and the matching `del_lock` would still be addressed to
%% `nonode@nohost` after distribution had renamed the node -- a
%% `gen_server:multi_call` to a node that no longer exists.
%%
%% So this is DREAM's `{go, _}`: wait for `node()` to stop being
%% `nonode@nohost`, then run the transaction.  Waiting by self-message rather
%% than by blocking keeps the controller able to serve other messages while it
%% waits.  After ?SYNC_MAX_ATTEMPTS the wait is abandoned and the controller
%% proceeds UNSYNCHRONISED, which is the pre-sync positional behaviour rather
%% than an unsound one; the `ac_tab` marker is still written so
%% `application:takeover/2` cannot hang waiting for a sync that will never come.
handle_info({try_sync_dacs, _Attempt}, #state{appls = []} = S) ->
    %% No distributed applications: nothing to agree on, no lock to take.
    mark_sync_done(),
    {noreply, S};
handle_info({try_sync_dacs, Attempt}, S) ->
    case {node(), Attempt < ?SYNC_MAX_ATTEMPTS} of
        {nonode@nohost, true} ->
            send_after(?SYNC_POLL_MS, {try_sync_dacs, Attempt + 1}),
            {noreply, S};
        {nonode@nohost, false} ->
            %% Distribution never came up.  A node with no distribution has no
            %% peers to disagree with, so proceeding is safe; say so rather
            %% than retrying forever.
            mark_sync_done(),
            {noreply, S};
        _ ->
            {NAppls, Known, RStarted} =
                global:trans({?LOCK_ID, sync_dacs},
                             fun() -> sync_dacs(S#state.appls) end),
            mark_sync_done(),
            {noreply, S#state{appls = NAppls, known = Known,
                              remote_started = RStarted}}
    end;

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
%%   start_it     -- this node is the first reachable node in the list and no
%%                   live peer already runs the app; the AC starts it locally
%%                   (OTP `:1101` -> `spawn_starter`).
%%   {started, Node} -- a peer is the primary: a reachable higher-priority peer
%%                   won the walk (configured order `[Peer, Self]`), the walk
%%                   caught a known holder, or the walk winner sat below this
%%                   node and the follow-up lookup found the live holder; the
%%                   AC records the app as running on `Node` and this node
%%                   stays a loaded standby (OTP `:1109`).
%%   {takeover, Node} -- this node won the walk and the follow-up holder lookup
%%                   found a live peer already running the app (with
%%                   `[Self, Peer]` a known holder triggers exactly this)
%%                   (`do_start_application_req/2`).
%%   not_started  -- no configured node is reachable yet; the AC marks the app
%%                   `started` but not `running`, leaving it loaded on this
%%                   standby node (OTP `:1109`).
%%
%% OTP equivalent: `handle_info({ac_start_application_req, AppName}, S)` ->
%% `start_appl/3` -> `start_distributed/6` -> `find_start_node/4` (`dist_ac.erl:409,
%% 788, 823, 1067`).  The simplified rule (no weight tie-break, no `global:trans`)
%% is documented in the module header.
%% The LOCAL, non-blocking lock (OTP `dist_ac.erl:409-427`).  It serialises
%% this node's placement against an `application:takeover/2` that is holding
%% the cluster-wide `{dist_ac, self()}` lock and is about to call into this
%% gen_server.  Taking the CLUSTER-WIDE lock here instead would deadlock: the
%% takeover holds the cluster lock and waits on this process's mailbox, while
%% this process would wait on the cluster lock.  On refusal the request is
%% re-sent to ourselves after 100ms, exactly as OTP does.
handle_info({ac_start_application_req, AppName}, S) ->
    Lock = {?LOCK_ID, self()},
    case global:set_lock(Lock, [node()], 0) of
        true ->
            Res = do_start_application_req(AppName, S),
            global:del_lock(Lock, [node()]),
            Res;
        false ->
            send_after(100, {ac_start_application_req, AppName}),
            {noreply, S}
    end;

%% handle_info({dist_ac_new_node, Vsn, Node, HisAppls, HisStarted}, S) --
%% a peer introduces itself.
%%
%% OTP `dist_ac.erl:511-519`: answer with OUR started set so the newcomer's
%% `wait_dacs/2` can complete, and record what it told us.  A newcomer sends
%% `HisStarted = []`; our answer carries ours.  Without this exchange a node
%% joining a running cluster has no way to learn that the app is already up
%% somewhere and would start a second copy.
handle_info({dist_ac_new_node, _Vsn, Node, _HisAppls, []}, S) ->
    MyStarted = my_started(S),
    {?DIST_AC, Node} ! {dist_ac_new_node, ?VSN, node(), S#state.appls, MyStarted},
    NKnown = add_known(Node, S#state.known),
    {noreply, S#state{known = NKnown}};
handle_info({dist_ac_new_node, _Vsn, Node, _HisAppls, HisStarted}, S) ->
    %% OTP dist_ac:handle_info/2 answers only the empty introduction.
    %% Nonempty answers normally reach wait_dacs/2. A delayed answer here
    %% still contributes its committed starts, without echoing another answer.
    NKnown = add_known(Node, S#state.known),
    {noreply, merge_started(HisStarted, S#state{known = NKnown})};

%% handle_info({dist_ac_app_started, Node, Name, Res}, S) -- a peer COMMITTED.
%%
%% OTP `dist_ac.erl:521-560`.  This is the cross-node half of a takeover or a
%% failover: the node that actually got the application running announces it,
%% and every other node updates to `{distributed, Node}`.  The node that still
%% holds the app `local` additionally tells its AC `{started, Node}`, whose
%% handler stops the local copy (`application_controller.erl:1142-1146`).  That
%% is what ends the brief two-instance overlap the takeover docs describe
%% (`application.erl:617`), and it is a positive handoff rather than each node
%% independently guessing who won.
handle_info({dist_ac_app_started, Node, Name, Res}, S) ->
    case lists:keyfind(Name, #appl.name, S#state.appls) of
        #appl{id = Id} = Appl ->
            NId = case {Id, Res} of
                      {_, {error, _}} ->
                          %% The remote start FAILED; nobody holds it.
                          undefined;
                      {local, _} ->
                          %% Another node took over from us: stop our copy.
                          ?AC ! {ac_change_application_req, Name, {started, Node}},
                          {distributed, Node};
                      _ ->
                          {distributed, Node}
                  end,
            NAppls = lists:keyreplace(Name, #appl.name, S#state.appls,
                                      Appl#appl{id = NId}),
            {noreply, S#state{appls = NAppls, known = add_known(Node, S#state.known)}};
        false ->
            RS = [{Node, Name} | S#state.remote_started],
            {noreply, S#state{remote_started = RS,
                              known = add_known(Node, S#state.known)}}
    end;

%% handle_info({ac_application_run, AppName, Res}, S) -- our AC finished a start.
%%
%% OTP `dist_ac.erl:428-440`: "We ordered a start, and here's the result. Tell
%% all other nodes."  This is the single announce point for every locally
%% committed start -- boot placement, failover, and takeover alike -- so the
%% broadcast cannot drift between those paths.  A pending
%% `application:takeover/2` caller is answered here, which is what releases the
%% cluster-wide lock it has been holding.
handle_info({ac_application_run, AppName, Res}, S) ->
    S1 = case lists:keyfind(AppName, #appl.name, S#state.appls) of
             #appl{} = Appl ->
                 NId = case Res of
                           ok -> local;
                           _ -> undefined
                       end,
                 S#state{appls = lists:keyreplace(AppName, #appl.name,
                                                  S#state.appls,
                                                  Appl#appl{id = NId})};
             false ->
                 S
         end,
    broadcast(S1, {dist_ac_app_started, node(), AppName, Res}),
    {noreply, reply_takeover(AppName, Res, S1)};

%% handle_info({ac_application_not_run, AppName}, S) -- our AC stopped the app
%% in response to a `stop_it`.  OTP `dist_ac.erl:480-504`.  No broadcast: the
%% node that caused the stop already announced its own commit.
handle_info({ac_application_not_run, AppName}, S) ->
    case lists:keyfind(AppName, #appl.name, S#state.appls) of
        #appl{id = local} = Appl ->
            NAppls = lists:keyreplace(AppName, #appl.name, S#state.appls,
                                      Appl#appl{id = undefined}),
            {noreply, S#state{appls = NAppls}};
        _ ->
            {noreply, S}
    end;


%% handle_info({nodedown, Node}, State) -- failover on peer disconnect.
%%
%% OTP `dist_ac.erl:621-651`:
%%   Finds apps whose `id` is `{distributed, Node}` (they were running on the
%%   failed node); transitions them to `{failover, Node}`; calls `restart_appls`
%%   which schedules `{internal_restart_appl, AppName}` after `restart_time` ms.
%%   `restart_appl/2` then re-runs `start_appl(req)` -> `start_distributed` ->
%%   `find_start_node`, which RE-ELECTS the new primary over the surviving
%%   nodes; ONLY the node that elects itself sends `ac_failover` (dist_ac.erl
%%   :823-829,961-974).
%%
%% R6a: DREAM mirrors that re-election.  On `{nodedown, Node}`, every standby
%% whose app was `{distributed, Node}` marks the app `{failover, Node}` and
%% schedules `{internal_restart_appl, Name}`.  The crucial correctness point is
%% in the `internal_restart_appl` handler below: it re-runs `find_start_node`
%% over the SURVIVING nodes and only this node -- when it is the new primary --
%% sends the AC the failover request.  For a 2-node `[n1, n2]` list, n2 is the
%% sole survivor and wins; for a 3-node `[n1, n2, n3]` list, n2 (next in order)
%% wins and n3 stands by, exactly as OTP's positional `find_start_node` decides.
handle_info({nodedown, Node}, S) ->
    %% Identify apps that were running on the failed node.
    NAppls = lists:map(
        fun(Appl) ->
            case Appl#appl.id of
                {distributed, N} when N =:= Node ->
                    %% Mark as failover candidate; the re-election happens when
                    %% `internal_restart_appl` fires.
                    Appl#appl{id = {failover, Node}};
                _ ->
                    Appl
            end
        end,
        S#state.appls
    ),
    Candidates = [A || #appl{id = {failover, N}} = A <- NAppls, N =:= Node],
    NKnown = lists:delete(Node, S#state.known),
    %% Drop what the departed node told us it was running.  A stale
    %% `remote_started` entry would make `already_started_elsewhere/2` keep
    %% every survivor standby for an app whose holder is gone -- the exact
    %% failure the failover path exists to prevent.  OTP filters the same set
    %% on nodedown (`dist_ac.erl:639-643`).
    NRStarted = [E || {N, _} = E <- S#state.remote_started, N =/= Node],
    restart_appls(Candidates),
    {noreply, S#state{appls = NAppls, known = NKnown, remote_started = NRStarted}};


%% handle_info({internal_restart_appl, Name}, State) -- delayed failover fire +
%% re-election.
%%
%% Scheduled by `restart_appls/1` after `restart_time` ms.  This is DREAM's
%% `restart_appl/2` (dist_ac.erl:961-974): re-run the start-node election over
%% the SURVIVING nodes and only act if this node is the new primary.
%%
%%   * id still `{failover, FoNode}` AND this node wins `find_start_node` over
%%     the surviving nodes -> send the AC the failover request
%%     `{ac_change_application_req, Name, {failover, FoNode, permanent}}`; the
%%     AC's `handle_info({ac_change_application_req, ...})` then `do_start`s the
%%     app locally (application_controller.erl:1157-1166).  This is OTP's
%%     `ac_failover/3` (dist_ac.erl:947-949).  Mark id `local`.
%%   * id still `{failover, _}` but ANOTHER surviving node wins -> this node
%%     stays standby; record the new primary as `{distributed, NewPrimary}` so a
%%     later nodedown of THAT node re-elects again.  (OTP keeps the app in
%%     `running` as `{distributed, NewPrimary}` via the winner's `{started, _}`
%%     broadcast; DREAM's simplified form sets it locally from the positional
%%     election, which is deterministic and matches.)
%%   * id moved on (e.g. takeover handled it, or no surviving reachable node) ->
%%     skip.
handle_info({internal_restart_appl, Name}, S) ->
    case lists:keyfind(Name, #appl.name, S#state.appls) of
        #appl{id = {failover, FoNode}, nodes = Nodes} = Appl ->
            Survivors = lists:delete(FoNode, flat_nodes(Nodes)),
            NId = case find_start_node(Survivors) of
                {ok, Node} when Node =:= node() ->
                    %% This node is the new primary -- fail over locally.
                    %% OTP: `ac_failover/3` (dist_ac.erl:947-949).
                    ?AC ! {ac_change_application_req, Name,
                           {failover, FoNode, permanent}},
                    local;
                {ok, NewPrimary} ->
                    %% Another surviving node is the new primary; stay standby.
                    {distributed, NewPrimary};
                not_started ->
                    %% No reachable surviving node; leave it failover-pending.
                    %% Nothing here retries: a later node-up is ignored (see the
                    %% header's partition-heal note). A peer's `{started, _}`
                    %% broadcast, an unload/reload of the app, or a delayed
                    %% nonempty introduction folded in by `merge_started/2`
                    %% moves the id from this state.
                    {failover, FoNode}
            end,
            NAppls = lists:keyreplace(Name, #appl.name, S#state.appls,
                                      Appl#appl{id = NId}),
            {noreply, S#state{appls = NAppls}};
        _ ->
            %% Already recovered or state moved on -- skip.
            {noreply, S}
    end;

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

%% mark_sync_done/0 -- publish OTP's `{sync_dacs, ok}` marker.
%%
%% OTP `dist_ac.erl:208` writes it after `sync_dacs/1` returns, and its
%% `wait_for_sync_dacs/0` (`dist_ac.erl:262-268`) spins on it before every
%% takeover and permit.  Without the marker `application:takeover/2` never
%% reaches its `global:trans` -- it loops in `wait_for_sync_dacs` forever.
%% `ac_tab` is a public named table owned by the AC, so this write succeeds
%% from here; it is guarded because a controller running without an AC (a bare
%% VM) has no such table.
mark_sync_done() ->
    try ets:insert(ac_tab, {sync_dacs, ok}) catch _:_ -> ok end.

%% do_start_application_req/2 -- the boot-time placement decision.
%%
%% Called by the `{ac_start_application_req, AppName}` handler with the LOCAL
%% `{dist_ac, self()}` lock held.  Decides whether THIS node starts the app and
%% answers the AC.
%%
%% OTP `dist_ac.erl:409` -> `start_appl/3` -> `start_distributed/6` ->
%% `find_start_node/5`.  The decision walk, in the order implemented here:
%%
%%   1. `find_start_node_priority/3` walks the configured nodes in priority
%%      order.  The first REACHABLE node wins, unless that node is already
%%      known to run the app (`remote_started` entry and still in `known`),
%%      in which case the walk answers `{already_started, Node}` (OTP's
%%      `{already_started, Node}` results, `dist_ac.erl:1069-1078`).  This is
%%      what stops a node joining a RUNNING cluster from starting a second
%%      copy: a peer that announced through the `sync_dacs` introduction or a
%%      `dist_ac_app_started` broadcast is caught inside the walk.
%%   2. If this node wins the walk, `already_started_elsewhere/2` is consulted
%%      before answering `start_it`: a live peer known to run the app turns the
%%      reply into `{takeover, RNode}` -- the lookup, not the walk, is what
%%      triggers the takeover (OTP: dist_ac.erl:831-837 & :814).
%%   3. If a peer wins the walk (its configured position can sit above or below
%%      this node's), the same lookup replaces the walk winner with the actual
%%      holder in the `{started, Node}` reply.
%%   4. No configured node is reachable: answer `not_started`, leaving it
%%      loaded.
%%
%% The standby reply is `{started, Node}`, NOT `not_started`: OTP's standby path
%% is `start_distributed` -> `ac_started(Type, Name, Node)` ->
%% `{ac_start_application_reply, Name, {started, Node}}` (`dist_ac.erl:843-851,
%% 925`), which routes through the AC's `handle_application_started/3`
%% (`application_controller.erl:1105 -> :993`) and records the app in BOTH the
%% AC's `#state.running` list (as `{App, {distributed, Node}}`) and
%% `#state.started`.  `which_applications/0` filters `{distributed, _}` entries
%% out (`:903-913`), so the app still reports loaded-not-running on the standby;
%% but being present in `running` is the precondition for the AC's failover
%% handler (`application_controller.erl:1140`) to fire when the primary goes
%% down.  Replying `not_started` leaves the app OUT of `running`, so the
%% failover `ac_change_application_req` hits the AC's `false` branch and does
%% nothing.
%%
%% No `dist_ac_app_started` broadcast happens here: the announce point is the
%% AC's `{ac_application_run, AppName, Res}` ack, which fires once the app is
%% actually running.  Announcing an intention rather than a commit would tell
%% peers to stop their copies before this node had one.
do_start_application_req(AppName, S) ->
    case lists:keyfind(AppName, #appl.name, S#state.appls) of
        #appl{nodes = Nodes} = Appl ->
            {NId, NewS} = case find_start_node_priority(flat_nodes(Nodes), AppName, S) of
                {ok, Node} when Node =:= node() ->
                    case already_started_elsewhere(AppName, S) of
                        {ok, RNode} ->
                            %% Lower-priority node is running the app; take it over.
                            %% OTP: dist_ac.erl:831-837 & :814.
                            ?AC ! {ac_start_application_reply, AppName, {takeover, RNode}},
                            NRStarted = [E || {_, A} = E <- S#state.remote_started, A =/= AppName],
                            {Appl#appl.id, S#state{remote_started = NRStarted}};
                        false ->
                            ?AC ! {ac_start_application_reply, AppName, start_it},
                            {Appl#appl.id, S}
                    end;
                {already_started, Node} ->
                    ?AC ! {ac_start_application_reply, AppName, {started, Node}},
                    {{distributed, Node}, S};
                {ok, Node} ->
                    ReplyNode = case already_started_elsewhere(AppName, S) of
                        {ok, RNode} -> RNode;
                        false -> Node
                    end,
                    ?AC ! {ac_start_application_reply, AppName, {started, ReplyNode}},
                    {{distributed, ReplyNode}, S};
                not_started ->
                    %% No reachable node in the list yet; leave it loaded.
                    ?AC ! {ac_start_application_reply, AppName, not_started},
                    {Appl#appl.id, S}
            end,
            NAppls = lists:keyreplace(AppName, #appl.name, NewS#state.appls,
                                      Appl#appl{id = NId}),
            {noreply, NewS#state{appls = NAppls}};
        false ->
            %% Not a distributed app we control (should not happen since the AC
            %% only routes controlled apps here).  Tell the AC to proceed.
            ?AC ! {ac_start_application_reply, AppName, start_it},
            {noreply, S}
    end.

%% find_start_node_priority/3 -- walk configured nodes in priority order,
%% checking whether a higher-priority node is reachable or already running.
%%
%% OTP `dist_ac.erl:1067-1084` (`find_start_node/5`).
find_start_node_priority([Node | Rest], AppName, S) ->
    case is_reachable(Node) of
        true ->
            case is_started_on_node(Node, AppName, S) of
                true ->
                    {already_started, Node};
                false ->
                    {ok, Node}
            end;
        false ->
            find_start_node_priority(Rest, AppName, S)
    end;
find_start_node_priority([], _AppName, _S) ->
    not_started.

is_started_on_node(Node, AppName, S) ->
    lists:member({Node, AppName}, S#state.remote_started) andalso
        lists:member(Node, S#state.known).


%% already_started_elsewhere/2 -- is a live peer already running this app?
%%
%% Reads the `remote_started` set built by the `sync_dacs` introduction and the
%% `dist_ac_app_started` broadcasts, ignoring entries for nodes that have since
%% left `known` (a stale entry would keep this node standby forever after the
%% holder died).  OTP's equivalent lookups are `keysearch(Name, 2,
%% S#state.remote_started)` in `find_start_node/5` (`dist_ac.erl:1069-1078`).
already_started_elsewhere(AppName, S) ->
    case [N || {N, A} <- S#state.remote_started,
               A =:= AppName, lists:member(N, S#state.known)] of
        [Node | _] -> {ok, Node};
        [] -> false
    end.

%% sync_dacs/1 -- the body of the cluster-wide start-up transaction.
%%
%% OTP `dist_ac.erl:203-241` (`sync_dacs/1`, `introduce_me/2`, `wait_dacs/4`).
%% Runs under `global:trans({dist_ac, sync_dacs}, ...)`.  OTP uses the same
%% shared requester identity, and `global` grants a lock immediately when the
%% requester identity matches an existing holder (`can_set_lock/1`), so this
%% lock does NOT serialise two nodes' syncs against each other.  It excludes
%% differently-identified holders of the `dist_ac` resource: an
%% `application:takeover/2` in flight (locked as `{dist_ac, self()}`) cannot
%% interleave with it, and vice versa.
%%
%% Returns `{Appls, Known, RemoteStarted}`.  With no distributed applications
%% configured there is nothing to agree on, so the transaction body is trivial
%% and no peer is contacted.
sync_dacs([]) ->
    {[], [], []};
sync_dacs(Appls) ->
    Peers = introduce_me(nodes(), Appls),
    RStarted = wait_dacs(Peers, []),
    {Appls, Peers, RStarted}.

%% introduce_me/2 -- announce ourselves to every peer that runs a dist_ac.
%%
%% OTP `dist_ac.erl:212-223`.  A peer with no dist_ac registered (a plain node,
%% or one still booting) is skipped rather than waited for.  `HisStarted` is
%% `[]` in our announcement: we have nothing running yet at this point in boot.
introduce_me(Nodes, Appls) ->
    Msg = {dist_ac_new_node, ?VSN, node(), Appls, []},
    lists:filter(
        fun(Node) ->
            case (try rpc:call(Node, erlang, whereis, [?DIST_AC])
                  catch _:_ -> undefined end) of
                Pid when is_pid(Pid) ->
                    {?DIST_AC, Node} ! Msg,
                    true;
                _ ->
                    false
            end
        end,
        Nodes
    ).

%% wait_dacs/2 -- collect one `dist_ac_new_node` answer per introduced peer.
%%
%% OTP `dist_ac.erl:225-243` blocks indefinitely per peer under `monitor_node`.
%% DREAM bounds the wait (see ?SYNC_PEER_TIMEOUT): consuming `{nodedown, _}`
%% here would swallow the failover events this same mailbox carries, and a peer
%% that never answers must not hold the cluster-wide lock open.  A peer that
%% times out contributes nothing to the merge; placement then falls back to the
%% positional election, which is the behaviour without any sync at all.
wait_dacs([], RStarted) ->
    RStarted;
wait_dacs([Node | Rest], RStarted) ->
    NRStarted =
        receive
            {dist_ac_new_node, _Vsn, Node, _HisAppls, HisStarted} ->
                HisStarted ++ RStarted
        after ?SYNC_PEER_TIMEOUT ->
            RStarted
        end,
    wait_dacs(Rest, NRStarted).

%% my_started/1 -- the `[{node(), AppName}]` set of apps running HERE.
%%
%% OTP `dist_ac.erl:513-518` builds exactly this to answer an introduction.
my_started(S) ->
    [{node(), A#appl.name} || A <- S#state.appls, A#appl.id =:= local].

%% merge_started/2 -- fold a peer's started set into `remote_started`, and mark
%% the matching appl records `{distributed, Node}`.
%%
%% OTP's `dist_merge/3` (`dist_ac.erl:519`) plus the `remote_started` bookkeeping
%% at `dist_ac.erl:556-560`.  A record we already hold `local` is NOT downgraded
%% here: an introduction is not a takeover commit, and only
%% `dist_ac_app_started` (or an explicit `application:takeover/2`) hands an app
%% away.
merge_started([], S) ->
    S;
merge_started([{Node, Name} | Rest], S) ->
    NS = case lists:keyfind(Name, #appl.name, S#state.appls) of
        #appl{id = local} ->
            S;
        #appl{} = Appl ->
            S#state{appls = lists:keyreplace(Name, #appl.name, S#state.appls,
                                             Appl#appl{id = {distributed, Node}})};
        false ->
            S
    end,
    RS = [{Node, Name} | [E || E <- NS#state.remote_started, E =/= {Node, Name}]],
    merge_started(Rest, NS#state{remote_started = RS, known = add_known(Node, NS#state.known)}).

%% broadcast/2 -- send a protocol message to every known peer's dist_ac.
broadcast(S, Msg) ->
    lists:foreach(fun(Node) -> {?DIST_AC, Node} ! Msg end, S#state.known).

%% reply_takeover/3 -- answer a pending `application:takeover/2` caller.
%%
%% OTP `dist_ac.erl:463-476` replies to the `t_reqs` entry when the AC's
%% `ac_application_run` arrives.  Replying is what lets OTP's
%% `takeover_application/2` return, which releases the cluster-wide
%% `global:trans` lock it holds -- so a takeover must never be answered before
%% the app is actually running here.
reply_takeover(AppName, Res, S) ->
    case lists:keyfind(AppName, 1, S#state.t_reqs) of
        {AppName, From} ->
            Reply = case Res of
                        ok -> ok;
                        {error, R} -> {error, R};
                        Other -> {error, Other}
                    end,
            gen_server:reply(From, Reply),
            S#state{t_reqs = lists:keydelete(AppName, 1, S#state.t_reqs)};
        false ->
            S
    end.

%% add_known/2 -- record a peer, without duplicating it.
add_known(Node, Known) ->
    case lists:member(Node, Known) of
        true -> Known;
        false -> [Node | Known]
    end.

%% app_nodes/2 -- the flattened configured node list for one app.
app_nodes(AppName, S) ->
    case lists:keyfind(AppName, #appl.name, S#state.appls) of
        #appl{nodes = Nodes} -> flat_nodes(Nodes);
        false -> []
    end.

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
%% DREAM: every case schedules the `{internal_restart_appl, Name}` event
%% through `send_after/2`: `restart_time = 0` delivers it into this
%% process's own mailbox at once, and a finite delay spawns a `send_timeout`
%% helper that delivers after the delay. The `internal_restart_appl` handler
%% then decides whether to request the start from the AC.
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

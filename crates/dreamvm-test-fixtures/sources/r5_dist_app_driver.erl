%% R5a distributed-application placement driver.
%%
%% Proves the boot-time placement rule that DREAM's `dreamvm_dist_ac` implements
%% (the simplified `dist_take_control` / `find_start_node`): a `{distributed,
%% App, [Nodes]}` application starts on the primary node only -- the first
%% reachable node in the configured list -- and is left loaded-but-not-running on
%% a standby node.
%%
%% The driver runs entirely in-VM against the real `application_controller.beam`
%% (no mock): it seeds the `kernel:distributed` env, starts `dreamvm_dist_ac`,
%% loads `r5_dist_app`, and starts it through `application:start/1`.  The real AC
%% -- seeing dist_ac registered as the app's controller -- routes the load + start
%% requests to dist_ac (`{ac_load_application_req, App}` /
%% `{ac_start_application_req, App}`), and dist_ac applies the primary-node rule.
%%
%% `run(Mode)` exercises both branches of the rule from a single, non-distributed
%% in-VM node (`node()` is `nonode@nohost`):
%%
%%   * Mode = primary  -- the configured list is `[node() | [other@host]]`.  The
%%     local node is the head and is reachable, so dist_ac replies `start_it`:
%%     the callback runs, `r5_dist_app_sup` is registered, and the app appears in
%%     `which_applications/0`.
%%   * Mode = standby  -- the configured list is `[other1@host, other2@host]`
%%     with NO reachable member (neither is `node()` nor a connected peer).
%%     find_start_node returns `not_started`, dist_ac replies `not_started`: the
%%     callback never runs, `r5_dist_app_sup` stays unbound, and the app is
%%     absent from `which_applications/0`.
%%
%% Returns `{placement, Running, SupRegistered}` where
%%   Running       :: boolean()  -- r5_dist_app in which_applications/0
%%   SupRegistered :: boolean()  -- whereis(r5_dist_app_sup) =/= undefined
%%
%% OTP source citations:
%%   ~/github/erlang/otp/lib/kernel/src/application_controller.erl
%%     handle_call({load_application, ...}) :665 (cntrl/3 -> dist_ac),
%%     handle_call({start_application, ...}) :696 (cntrl/3 -> dist_ac),
%%     handle_info({ac_start_application_reply, ...}) :1095.
%%   ~/github/erlang/otp/lib/kernel/src/dist_ac.erl
%%     dist_take_control/1 :1378, find_start_node/4 :1067,
%%     handle_info({ac_load_application_req, ...}) :400,
%%     handle_info({ac_start_application_req, ...}) :409.
-module(r5_dist_app_driver).
-export([run/1]).

node_list(primary) -> [node(), 'r5_other@127.0.0.1'];
node_list(standby) -> ['r5_other1@127.0.0.1', 'r5_other2@127.0.0.1'].

app_resource() ->
    {application, r5_dist_app, [
        {description, "R5 distributed-app placement fixture"},
        {vsn, "1.0"},
        {mod, {r5_dist_app, []}},
        {applications, [kernel]},
        {registered, [r5_dist_app_sup, r5_dist_app_server]}
    ]}.

run(Mode) ->
    NodeList = node_list(Mode),
    %% Seed the kernel:distributed env BEFORE dist_ac starts -- dist_ac reads it
    %% in init/1.  Shape: [{App, [Node, ...]}].
    ok = application:set_env(kernel, distributed, [{r5_dist_app, NodeList}]),

    %% Start DREAM's dist_ac.  init/1 calls dist_take_control (registering
    %% dist_ac as r5_dist_app's controller) and subscribes monitor_nodes(true).
    {ok, _DistAc} = dreamvm_dist_ac:start_link(),

    %% Load the app resource so the AC knows it (load is not start).  The AC waits
    %% for dist_ac's ac_load_application_reply before returning.
    ok = case application:load(app_resource()) of
             ok -> ok;
             {error, {already_loaded, r5_dist_app}} -> ok
         end,

    %% Start it.  The AC routes the controlled app's start through dist_ac, which
    %% applies the primary-node rule.
    StartRes = application:start(r5_dist_app),

    Running = lists:keymember(r5_dist_app, 1, application:which_applications()),
    SupRegistered = whereis(r5_dist_app_sup) =/= undefined,
    {placement, Running, SupRegistered, StartRes}.

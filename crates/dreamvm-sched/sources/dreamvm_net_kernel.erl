%% DREAM net_kernel surrogate.
%%
%% OTP's `net_kernel` is a gen_server registered under the name `net_kernel`
%% that every distributed Erlang node runs.  DREAM owns its own native Rust
%% distribution layer and withholds `-name`/`-sname` from `init` flags so OTP's
%% `net_kernel` never starts (it would try to start `prim_inet`-backed TCP
%% distribution, which DREAM stubs out deliberately -- see B-DIST in daemon_cmd).
%%
%% The consequence: pure-OTP code that targets the registered name `net_kernel`
%% directly -- notably `net_adm:ping/1` -- fails to find it, returns `pang` for
%% live peers, and violates BEAM compatibility.
%%
%% `net_adm:ping(Node)` (OTP `lib/kernel/src/net_adm.erl:101`):
%%
%%   ping(Node) when is_atom(Node) ->
%%       case catch gen:call({net_kernel, Node},
%%                           '$gen_call',
%%                           {is_auth, node()},
%%                           infinity) of
%%           {ok, yes} -> pong;
%%           _ ->
%%               erlang:disconnect_node(Node),
%%               pang
%%       end.
%%
%% It sends a `gen_server:call`-shaped message `{is_auth, CallerNode}` to the
%% registered process `net_kernel` on the remote peer and expects the reply
%% `yes` (`lib/kernel/src/net_kernel.erl:1229`):
%%
%%   handle_call({is_auth, _Node}, From, State) ->
%%       async_reply({reply, yes, State}, From);
%%
%% This shim registers under the name `net_kernel` and handles that query plus
%% the connection and state calls DREAM's native distribution path needs. Other
%% calls return `{error, unsupported}`; other messages are discarded. The shim
%% is started as a `KernelProcess`
%% by the daemon boot path when the node has a name (i.e. runs distributed),
%% immediately before the dist listener binds, so incoming `is_auth` queries
%% can be answered as soon as the first peer dials.
%%
%% OTP source references:
%%   `lib/kernel/src/net_adm.erl:101` -- `ping/1`
%%   `lib/kernel/src/net_kernel.erl:1229` -- `handle_call({is_auth, ...})`
%%   `lib/kernel/src/auth.erl:91` -- `is_auth/1` (deprecated wrapper)

-module(dreamvm_net_kernel).

-behaviour(gen_server).

-export([start_link/0]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2, terminate/2,
         code_change/3]).

%% start_link/0 -- register as `net_kernel`.
%%
%% OTP `net_kernel.erl` uses `{local, net_kernel}` for its own registration.
%% We use the same name so `whereis(net_kernel)` resolves to this process and
%% the dist-message router can deliver `{is_auth, _}` gen_server calls to it.
start_link() ->
    gen_server:start_link({local, net_kernel}, ?MODULE, [], []).

init([]) ->
    {ok, []}.

%% The single call this shim exists to handle: `net_adm:ping/1` sends
%% `{is_auth, CallerNode}` as a `gen_server:call` to `{net_kernel, PeerNode}`.
%% If the message arrives here, the dist handshake succeeded (only authorised
%% peers can send to us) -- the correct answer is `yes`.
%%
%% OTP reference: `lib/kernel/src/net_kernel.erl:1229`:
%%   handle_call({is_auth, _Node}, From, State) ->
%%       async_reply({reply, yes, State}, From);
handle_call({is_auth, _Node}, _From, State) ->
    {reply, yes, State};
%% `net_kernel:connect_node(Node)` (OTP `lib/kernel/src/net_kernel.erl`):
%%
%%   connect_node(Node) when is_atom(Node) ->
%%       request({connect, normal, Node}).
%%
%% `request/1` calls `gen_server:call(net_kernel, {connect, normal, Node})`, so
%% the connect lands here. OTP's `net_kernel` runs `setup/5` (the dist
%% handshake) and replies `true`/`false`. DREAM owns the dist transport outside
%% this gen_server, so we bridge to `dreamvm_internal:connect_node/1` -- a BIF that
%% enqueues the dial for the daemon serve loop and TRAPS until it resolves,
%% returning the same boolean. This makes `net_kernel:connect_node/1` and
%% `net_adm:ping/1`'s explicit-connect callers DIAL a peer from inside the VM.
%%
%% OTP reference: `lib/kernel/src/net_kernel.erl` `connect_node/1` ->
%% `handle_call({connect, _, Node}, ...)` -> `setup/5`.
handle_call({connect, _Type, Node}, _From, State) when is_atom(Node) ->
    {reply, dreamvm_internal:connect_node(Node), State};
%% `net_kernel:get_net_ticktime()` (OTP `lib/kernel/src/net_kernel.erl:465`):
%%
%%   get_net_ticktime() -> ticktime_res(request(ticktime)).
%%
%% `request(ticktime)` is `gen_server:call(net_kernel, ticktime)`, so the call
%% lands here.  OTP replies `T = State#state.tick#tick.time` -- the tick time in
%% MILLISECONDS -- and `ticktime_res/1` divides by 1000 to yield SECONDS
%% (`net_kernel.erl:681`).  This is load-bearing for `erl -remsh <dream-node>`:
%% `user_drv:init_remote_shell/3` (`user_drv.erl:310`) does
%% `erpc:call(RemoteNode, net_kernel, get_net_ticktime, [])` and feeds the
%% result to `ticktime_res`; without a numeric reply here the remsh client
%% crashes with `function_clause` in `net_kernel:ticktime_res/1`.  DREAM does
%% not support changing the tick time, so the shim replies the OTP default
%% (60000 ms -> 60 s); the `{ongoing_change_to, T}` variant never arises.
%%
%% OTP reference: `net_kernel.erl:1256` handle_call(ticktime, ...) -> T (ms).
handle_call(ticktime, _From, State) ->
    {reply, 60000, State};
%% `user_drv:init_remote_shell/3` aligns the client's tick time with the remote
%% node before it starts the shell group. The default-to-default request is a
%% no-op, exactly as OTP's net_kernel reply for an unchanged tick time.
%%
%% DREAM's native transport currently uses the OTP default (60 seconds), so a
%% request for another value stays explicitly unsupported rather than claiming
%% to reconfigure a transport that did not change.
handle_call({new_ticktime, 60000, _TransitionPeriod}, _From, State) ->
    {reply, unchanged, State};
handle_call(nodename, _From, State) ->
    {reply, node(), State};
%% `net_kernel:get_state()` (OTP `lib/kernel/src/net_kernel.erl:1322`) reports
%% the node's static/dynamic naming state as a map. `name_type` follows
%% `erts_internal:dynamic_node_name/0`; `name` is `node()` and `name_domain`
%% follows the `-name` (longnames) vs `-sname` (shortnames) flag via the
%% interp-intercepted `net_kernel:longnames/0`. That function reads the init
%% flags rather than calling this gen_server, so there is no re-entrant call.
%%
%% OTP reference: `net_kernel.erl:1322` handle_call(get_state, ...).
handle_call(get_state, _From, State) ->
    NameDomain = case net_kernel:longnames() of
                     true -> longnames;
                     _ -> shortnames
                 end,
    NameType = case erts_internal:dynamic_node_name() of
                   true -> dynamic;
                   false -> static
               end,
    Return = #{started => NameType,
               name_type => NameType,
               name => node(),
               name_domain => NameDomain},
    {reply, Return, State};
handle_call(_Req, _From, State) ->
    {reply, {error, unsupported}, State}.

handle_cast(_Msg, State) ->
    {noreply, State}.

handle_info(_Msg, State) ->
    {noreply, State}.

terminate(_Reason, _State) ->
    ok.

code_change(_OldVsn, State, _Extra) ->
    {ok, State}.

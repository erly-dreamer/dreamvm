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

-export([start_link/0, start_link/1]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2, terminate/2,
         code_change/3]).

%% start_link/0 -- register as `net_kernel`.
%%
%% OTP `net_kernel.erl` uses `{local, net_kernel}` for its own registration.
%% We use the same name so `whereis(net_kernel)` resolves to this process and
%% the dist-message router can deliver `{is_auth, _}` gen_server calls to it.
start_link() ->
    gen_server:start_link({local, net_kernel}, ?MODULE, static, []).

%% start_link/1 -- the `net_kernel` child of a dynamically started `net_sup`.
%%
%% `net_kernel:start/1,2` runs OTP's own `erl_distribution:start/1`, whose
%% `net_sup` child list ends with `{net_kernel, start_link, [Opts]}`
%% (`lib/kernel/src/erl_distribution.erl:98`). The VM routes that one call
%% here, so the loaded OTP supervisors stay in charge of the lifecycle and
%% only the transport underneath them is native.
%%
%% The options are completed exactly as `net_kernel:make_init_opts/1` does
%% (`lib/kernel/src/net_kernel.erl:922`), then handed to the native
%% distribution owner, which binds the listener, registers with EPMD and
%% publishes the node identity before it answers `{Ref, Result}`. The return
%% values follow `net_kernel:start_link/1` (`net_kernel.erl:911`): `{ok, Pid}`,
%% or `exit(nodistribution)` when the bring-up fails.
start_link(Opts) when is_map(Opts) ->
    #{name := Name,
      name_domain := NameDomain,
      net_ticktime := NetTicktime,
      net_tickintensity := NetTickIntensity,
      dist_listen := DistListen,
      hidden := Hidden} = make_init_opts(Opts),
    Ref = make_ref(),
    Started =
        case DistListen of
            true ->
                ok = dreamvm_internal:start_distribution(
                       Name, NameDomain, NetTicktime, NetTickIntensity,
                       Hidden, Ref),
                receive {Ref, Result} -> Result end;
            false ->
                %% OTP's `start_protos_no_listen/4` path (and the dynamic
                %% `undefined` node name it serves) has no native owner.
                {error, dist_listen_false_not_supported}
        end,
    case Started of
        ok ->
            case gen_server:start_link({local, net_kernel}, ?MODULE, dynamic, []) of
                {ok, Pid} ->
                    {ok, Pid};
                {error, {already_started, Pid}} ->
                    {ok, Pid};
                _Error ->
                    _ = dreamvm_internal:stop_distribution(),
                    exit(nodistribution)
            end;
        {error, {duplicate_name, Node}} ->
            %% `start_protos_listen/6` and `proto_error/3` with `CleanHalt = false`
            %% (`net_kernel.erl:2680`, `net_kernel.erl:2706`).
            error_logger:info_msg("Protocol 'inet_tcp': the name " ++ atom_to_list(Node) ++
                                      " seems to be in use by another Erlang node\n"),
            exit(nodistribution);
        {error, Reason} ->
            %% `register_error/3` with `CleanHalt = false` (`net_kernel.erl:2699`).
            error_logger:info_msg(
              "Protocol 'inet_tcp': " ++
                  lists:flatten(io_lib:format("register/listen error: ~p", [Reason])) ++
                  "\n"),
            exit(nodistribution)
    end.

make_init_opts(Opts) ->
    NTT1 = case maps:find(net_ticktime, Opts) of
               {ok, NTT0} ->
                   NTT0 * 1000;
               error ->
                   case application:get_env(kernel, net_ticktime) of
                       {ok, NTT0} when is_integer(NTT0), NTT0 < 1 ->
                           1000;
                       {ok, NTT0} when is_integer(NTT0) ->
                           NTT0 * 1000;
                       _ ->
                           60000
                   end
           end,
    NTI = case maps:find(net_tickintensity, Opts) of
              {ok, NTI0} ->
                  NTI0;
              error ->
                  case application:get_env(kernel, net_tickintensity) of
                      {ok, NTI0} when is_integer(NTI0), NTI0 < 4 ->
                          4;
                      {ok, NTI0} when is_integer(NTI0), NTI0 > 1000 ->
                          1000;
                      {ok, NTI0} when is_integer(NTI0) ->
                          NTI0;
                      _ ->
                          4
                  end
          end,
    NTT = if NTT1 rem NTI =:= 0 -> NTT1;
             true -> ((NTT1 div NTI) + 1) * NTI
          end,
    ND = maps:get(name_domain, Opts, longnames),
    DL = case lists:splitwith(fun(C) -> C =/= $@ end,
                              atom_to_list(maps:get(name, Opts))) of
             {"undefined", _} ->
                 false;
             _ ->
                 case maps:find(dist_listen, Opts) of
                     error -> dist_listen_argument();
                     {ok, false} -> false;
                     _ -> true
                 end
         end,
    H = case DL of
            false ->
                true;
            true ->
                case maps:find(hidden, Opts) of
                    error -> hidden_argument();
                    {ok, true} -> true;
                    _ -> false
                end
        end,
    Opts#{net_ticktime => NTT,
          net_tickintensity => NTI,
          name_domain => ND,
          dist_listen => DL,
          hidden => H}.

dist_listen_argument() ->
    case init:get_argument(dist_listen) of
        {ok, [["false" | _] | _]} -> false;
        _ -> true
    end.

hidden_argument() ->
    case init:get_argument(hidden) of
        {ok, [[] | _]} -> true;
        {ok, [["true" | _] | _]} -> true;
        _ -> false
    end.

%% The state records which owner started distribution: `static` for a
%% `-sname`/`-name` boot, `dynamic` for `net_kernel:start/1,2`. Only the
%% dynamic owner tears the native transport down when `net_sup` stops it.
init(Owner) ->
    case Owner of
        dynamic -> process_flag(trap_exit, true);
        static -> ok
    end,
    {ok, Owner}.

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
%% crashes with `function_clause` in `net_kernel:ticktime_res/1`. The native
%% query reads the distribution owner's stable value or transition target.
%%
%% OTP reference: `net_kernel.erl:1256` handle_call(ticktime, ...) -> T (ms).
handle_call(ticktime, _From, State) ->
    {reply, dreamvm_internal:get_net_ticktime(), State};
handle_call({new_ticktime, Ticktime, TransitionPeriod}, _From, State) ->
    {reply, dreamvm_internal:set_net_ticktime(Ticktime, TransitionPeriod), State};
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

terminate(_Reason, dynamic) ->
    _ = dreamvm_internal:stop_distribution(),
    ok;
terminate(_Reason, _State) ->
    ok.

code_change(_OldVsn, State, _Extra) ->
    {ok, State}.

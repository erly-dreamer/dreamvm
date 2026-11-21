%% DREAM net_kernel surrogate.
%%
%% OTP's `net_kernel` is the gen_server registered as `net_kernel` that every
%% distributed node runs. It drives distribution through `inet_tcp_dist` and
%% `prim_inet` ports. DREAM terminates distribution in Rust (`CoreDreamNode`), so
%% this module takes `net_kernel`'s place as the `net_kernel` child of OTP's own
%% `net_sup` (`lib/kernel/src/erl_distribution.erl:98`). The VM routes that one
%% child start, `net_kernel:start_link/1`, to `start_link/1` below, both for a
%% `-sname`/`-name` boot and for `net_kernel:start/1,2`; the rest of
%% `net_kernel` stays OTP code.
%%
%% Pure-OTP code reaches the registered name directly. Notably
%% `net_adm:ping/1` (`lib/kernel/src/net_adm.erl:101`) sends `{is_auth, Node}`
%% as a `gen_server:call` and expects `yes` (`net_kernel.erl:1229`). The
%% surrogate answers that query plus the connection and state calls the native
%% distribution path needs. Other calls return `{error, unsupported}`; other
%% messages are discarded.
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
    gen_server:start_link({local, net_kernel}, ?MODULE, bare, []).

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
    case gen_server:start_link({local, net_kernel}, ?MODULE,
                               {start, make_init_opts(Opts)}, []) of
        {ok, Pid} ->
            {ok, Pid};
        {error, {already_started, Pid}} ->
            {ok, Pid};
        _Error ->
            exit(nodistribution)
    end.

%% Brings distribution up from `init/1`, as `net_kernel:init/1` does: the name is
%% registered first, so no peer reaches the node before `net_kernel` answers.
%% With `dist_listen` false the node only dials out; one named `undefined`
%% takes its name from the first peer it connects to (`start_protos_no_listen/4`,
%% `net_kernel.erl:2600`).
start_native(Opts) ->
    case no_epmd_registrar() of
        true -> {error, nodistribution};
        false -> start_native_transport(Opts)
    end.

%% `erl -no_epmd` leaves out OTP's EPMD client, so the default `erl_epmd`
%% registrar has nowhere to register: OTP's listen fails, and the native
%% transport must not register with EPMD in its place.
no_epmd_registrar() ->
    init:get_argument(no_epmd) =/= error
        andalso net_kernel:epmd_module() =:= erl_epmd.

start_native_transport(#{name := Name,
               name_domain := NameDomain,
               net_ticktime := NetTicktime,
               net_tickintensity := NetTickIntensity,
               dist_listen := DistListen,
               hidden := Hidden}) ->
    Ref = make_ref(),
    ok = dreamvm_internal:start_distribution(
           Name, NameDomain, NetTicktime, NetTickIntensity, Hidden, DistListen, Ref),
    receive {Ref, Result} -> Result end.

%% `net_kernel`'s failure reports with `CleanHalt = false` (`net_kernel.erl:2659-2712`).
report_start_error({duplicate_name, Node}) ->
    error_logger:info_msg("Protocol 'inet_tcp': the name " ++ atom_to_list(Node) ++
                              " seems to be in use by another Erlang node\n");
report_start_error({info_msg, Text}) ->
    %% `create_name/3` (`net_kernel.erl:2404`) for a name it cannot build.
    error_logger:info_msg(Text);
report_start_error(Reason) ->
    error_logger:info_msg(
      "Protocol 'inet_tcp': " ++
          lists:flatten(io_lib:format("register/listen error: ~p", [Reason])) ++ "\n").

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

%% The state records which owner started distribution: `static` for the
%% `net_sup` of a `-sname`/`-name` boot, `dynamic` for the `net_sup_dynamic` of
%% `net_kernel:start/1,2`, and `bare` for a boot surrogate with no `net_sup`
%% (and so no `auth`). Only the dynamic owner tears the native transport down
%% when its supervisor stops it.
init({start, Opts}) ->
    process_flag(trap_exit, true),
    case start_native(Opts) of
        ok ->
            %% A `-setcookie Node Cookie` for the name just taken becomes our
            %% cookie, as `net_kernel` syncs it once the node is named
            %% (`net_kernel.erl:2611`, `net_kernel.erl:2668`).
            auth:sync_cookie(),
            case Opts of
                #{supervisor := net_sup_dynamic} -> {ok, dynamic};
                _ -> {ok, static}
            end;
        {error, Reason} ->
            report_start_error(Reason),
            {stop, Reason}
    end;
init(bare) ->
    {ok, bare}.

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
%% this gen_server: `dreamvm_internal:connect_node/2` starts the dial and the
%% distribution owner answers `{Ref, true | false}` once it settles.
%%
%% A helper process makes the dial and replies, as `net_kernel` replies once the
%% connection is set up: the handshake asks this process for its cookie, so the
%% surrogate must stay free to answer while the dial is in flight.
%%
%% OTP reference: `lib/kernel/src/net_kernel.erl` `connect_node/1` ->
%% `handle_call({connect, _, Node}, ...)` -> `setup/5`.
handle_call({connect, _Type, Node}, From, State) when is_atom(Node) ->
    _ = spawn(fun() ->
                      Ref = make_ref(),
                      ok = dreamvm_internal:connect_node(Node, Ref),
                      receive {Ref, Result} -> gen_server:reply(From, Result) end
              end),
    {noreply, State};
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
%% the node's naming state as a map. `started` is `static` under the `net_sup`
%% of a `-sname`/`-name` boot and `dynamic` otherwise; `name_type` and `name`
%% follow `erts_internal:dynamic_node_name/0`. `name_domain` follows the `-name`
%% (longnames) vs `-sname` (shortnames) flag via the interp-intercepted
%% `net_kernel:longnames/0`, which reads the init flags rather than calling this
%% gen_server, so there is no re-entrant call.
handle_call(get_state, _From, State) ->
    Started = case State of
                  dynamic -> dynamic;
                  _ -> static
              end,
    {NameType, Name} = case {erts_internal:dynamic_node_name(), node()} of
                           {false, Node} -> {static, Node};
                           {true, nonode@nohost} -> {dynamic, undefined};
                           {true, Node} -> {dynamic, Node}
                       end,
    NameDomain = case net_kernel:longnames() of
                     true -> longnames;
                     _ -> shortnames
                 end,
    Return = #{started => Started,
               name_type => NameType,
               name => Name,
               name_domain => NameDomain},
    {reply, Return, State};
handle_call(_Req, _From, State) ->
    {reply, {error, unsupported}, State}.

handle_cast(_Msg, State) ->
    {noreply, State}.

%% The native handshake asks for the cookie of `Node` right before it
%% authenticates, as `net_kernel`'s connection setup asks `auth:get_cookie/1`
%% (`lib/kernel/src/net_kernel.erl`, `dist_util`). A helper process makes the
%% `auth` call, so a slow or suspended `auth` stalls only that handshake, whose
%% setup deadline then fails it.
handle_info({dreamvm_cookie_request, Id, _Node}, bare = State) ->
    _ = dreamvm_internal:cookie_reply(Id, default),
    {noreply, State};
handle_info({dreamvm_cookie_request, Id, Node}, State) ->
    _ = spawn(fun() -> dreamvm_internal:cookie_reply(Id, handshake_cookie(Node)) end),
    {noreply, State};
handle_info(_Msg, State) ->
    {noreply, State}.

handshake_cookie(Node) ->
    case whereis(auth) of
        undefined ->
            absent;
        _ ->
            try auth:get_cookie(Node) of
                Cookie when is_atom(Cookie) -> {cookie, Cookie};
                _ -> invalid
            catch
                exit:_ -> unavailable
            end
    end.

terminate(_Reason, dynamic) ->
    _ = dreamvm_internal:stop_distribution(),
    ok;
terminate(_Reason, _State) ->
    ok.

code_change(_OldVsn, State, _Extra) ->
    {ok, State}.

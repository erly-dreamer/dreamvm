%% DREAM net_kernel surrogate.
%%
%% OTP's `net_kernel` is the gen_server registered as `net_kernel` that every
%% distributed node runs. It drives distribution through `inet_tcp_dist` and
%% `prim_inet` ports. DREAM terminates the handshake and every connection in
%% Rust (`CoreDreamNode`), so OTP's own `net_kernel:start_link/1` starts the
%% `net_kernel` child of `net_sup` (`lib/kernel/src/erl_distribution.erl:98`,
%% `lib/kernel/src/net_kernel.erl:911`) with OTP's completed options, and the VM
%% answers that server's `gen_server` callbacks (`init/1`, `handle_call/3`,
%% `handle_cast/2`, `handle_info/2`, `terminate/2`, `code_change/3`) from this
%% module. Every other `net_kernel` export stays OTP code.
%%
%% `init/1` runs `net_kernel`'s own listen sequence in this process
%% (`inet_tcp_dist:fam_listen/4`): the `epmd_module` chooses the port and
%% registers the name, and its creation names the node, so a custom registrar
%% sees the same calls from the same processes as under OTP. Only the bind and
%% the accept loop underneath are native.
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

-export([start_link/0]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2, terminate/2,
         code_change/3]).

%% start_link/0 -- register as `net_kernel` for a named boot without `net_sup`;
%% `ignore` when the boot names no node.
%%
%% OTP `net_kernel.erl` uses `{local, net_kernel}` for its own registration.
%% We use the same name so `whereis(net_kernel)` resolves to this process and
%% the dist-message router can deliver `{is_auth, _}` gen_server calls to it.
start_link() ->
    gen_server:start_link({local, net_kernel}, ?MODULE, bare, []).

%% The state records which owner started distribution: `static` for the
%% `net_sup` of a `-sname`/`-name` boot, `dynamic` for the `net_sup_dynamic` of
%% `net_kernel:start/1,2`, and `bare` for a boot surrogate with no `net_sup`
%% (and so no `auth`). Only the dynamic owner tears the native transport down
%% when its supervisor stops it.
%%
%% `net_kernel:init/1` (`net_kernel.erl:1004`) for the options OTP's
%% `make_init_opts/1` completed. As there, the node is named before `init/1`
%% returns, so no peer reaches it before `net_kernel` answers.
init(#{name := Name,
       name_domain := NameDomain,
       net_ticktime := NetTicktime,
       net_tickintensity := NetTickIntensity,
       clean_halt := CleanHalt,
       supervisor := Supervisor,
       dist_listen := DistListen,
       hidden := Hidden}) ->
    process_flag(trap_exit, true),
    %% OTP's own registrar needs an EPMD; a custom `epmd_module` never touches one,
    %% and `-no_epmd` leaves `erl_epmd` out of `net_sup` (`erl_distribution.erl`).
    ErlEpmd = net_kernel:epmd_module() =:= erl_epmd
        andalso init:get_argument(no_epmd) =:= error,
    Ref = make_ref(),
    ok = dreamvm_internal:start_distribution(
           Name, NameDomain, NetTicktime, NetTickIntensity, Hidden, DistListen,
           ErlEpmd, Ref),
    Started = receive {Ref, Result} -> listen(Result) end,
    case Started of
        ok ->
            %% A `-setcookie Node Cookie` for the name just taken becomes our
            %% cookie, as `net_kernel` syncs it once the node is named
            %% (`net_kernel.erl:2611`, `net_kernel.erl:2668`).
            auth:sync_cookie(),
            %% A dynamic name, which implies `dist_listen` false, is recorded
            %% for `is_alive/0` as `start_protos_no_listen/4` does
            %% (`net_kernel.erl:2604`).
            _ = case Name of
                    undefined -> erts_internal:dynamic_node_name(true);
                    _ -> ok
                end,
            case Supervisor of
                net_sup_dynamic -> {ok, dynamic};
                _ -> {ok, static}
            end;
        {error, Reason} ->
            %% A boot's `net_sup` halts the node when no protocol starts, and
            %% otherwise the start fails with `badarg` once the failure is
            %% reported (`net_kernel:start_protos/4`, `net_kernel.erl:2589`).
            report_start_error(CleanHalt, Reason),
            case CleanHalt of
                true ->
                    halt(1);
                false ->
                    ok = erts_internal:dynamic_node_name(false),
                    {stop, {error, badarg}}
            end
    end;
init(bare) ->
    %% Not trapping exits: this server's starter returns at once, and a trapping
    %% `gen_server` stops when its parent exits.
    %%
    %% A `-sname`/`-name` boot whose kernel started no `net_sup`: this process
    %% binds and registers the node itself, starting the registrar `net_sup`
    %% would have started (`erl_distribution.erl`), so registration is the same
    %% `epmd_module` sequence as a kernel boot's.
    %% A boot with no node name runs no `net_kernel`, as under OTP.
    case dreamvm_internal:boot_node() of
        none ->
            ignore;
        Node ->
            EpmdMod = net_kernel:epmd_module(),
            _ = case init:get_argument(no_epmd) of
                    error -> EpmdMod:start_link();
                    _ -> ignore
                end,
            case listen({listen, Node}) of
                ok ->
                    {ok, bare};
                {error, Reason} ->
                    report_start_error(true, Reason),
                    halt(1)
            end
    end.

%% A node that is already running or only dials out needs nothing more. A node
%% that listens is bound and registered as `inet_tcp_dist:fam_listen/4` does
%% (`lib/kernel/src/inet_tcp_dist.erl:175`), and any failure of that sequence
%% is caught and reported as `net_kernel:start_protos_listen/6` does
%% (`net_kernel.erl:2658`). An abandoned node releases its listener.
listen({listen, Node}) ->
    try register_listener(Node) of
        ok -> ok;
        Error -> abandon(Error)
    catch
        error:undef -> abandon({error, {info_msg, proto_text("not supported\n")}});
        _:Reason -> abandon({error, Reason})
    end;
listen(Result) ->
    Result.

abandon(Error) ->
    _ = dreamvm_internal:stop_distribution(),
    Error.

register_listener(Node) ->
    [NameText, Host] = string:split(atom_to_list(Node), "@"),
    Name = list_to_atom(NameText),
    EpmdMod = net_kernel:epmd_module(),
    {First, Last} = case call_epmd_function(EpmdMod, listen_port_please, [Name, Host]) of
                        {ok, 0} -> get_port_range();
                        {ok, PortNum} -> {PortNum, PortNum}
                    end,
    case dreamvm_internal:listen_distribution(First, Last) of
        {ok, Port} ->
            case EpmdMod:register_node(Name, Port, inet) of
                {ok, Creation} ->
                    dreamvm_internal:publish_distribution(creation(Creation));
                {error, duplicate_name} ->
                    {error, {duplicate_name, Node}};
                Error ->
                    Error
            end;
        Error ->
            Error
    end.

%% `inet_tcp_dist:call_epmd_function/3` (`inet_tcp_dist.erl:549`).
call_epmd_function(Mod, Fun, Args) ->
    case erlang:function_exported(Mod, Fun, length(Args)) of
        true -> apply(Mod, Fun, Args);
        _ -> apply(erl_epmd, Fun, Args)
    end.

%% `inet_tcp_dist:get_port_range/0` (`inet_tcp_dist.erl:198`).
get_port_range() ->
    case application:get_env(kernel, inet_dist_listen_min) of
        {ok, N} when is_integer(N) ->
            case application:get_env(kernel, inet_dist_listen_max) of
                {ok, M} when is_integer(M) -> {N, M};
                _ -> {N, N}
            end;
        _ ->
            {0, 0}
    end.

%% `net_kernel:set_node/2` takes a negative creation (a registrar with no EPMD,
%% `erl_epmd.erl:304`) as a request for a fresh one: `create_creation/0` and
%% `wrap_creation/1` (`net_kernel.erl:2631-2650`).
creation(Creation) when Creation >= 0 ->
    Creation;
creation(_) ->
    Cr = try binary:decode_unsigned(crypto:strong_rand_bytes(4))
         catch _:_ -> rand:uniform((1 bsl 32) - 1)
         end,
    wrap_creation(Cr).

wrap_creation(Cr) when Cr >= 4 andalso Cr < (1 bsl 32) ->
    Cr;
wrap_creation(Cr) ->
    wrap_creation((Cr + 4) band ((1 bsl 32) - 1)).

%% `net_kernel`'s failure reports (`net_kernel.erl:2659-2712`): logged when the
%% start may fail cleanly, printed to the console by a boot's `net_sup`.
report_start_error(CleanHalt, {duplicate_name, Node}) ->
    proto_error(CleanHalt, "the name " ++ atom_to_list(Node) ++
                    " seems to be in use by another Erlang node\n");
report_start_error(_CleanHalt, {info_msg, Text}) ->
    %% `create_name/3` (`net_kernel.erl:2404`) for a name it cannot build.
    error_logger:info_msg(Text);
report_start_error(false, Reason) ->
    proto_error(false,
                lists:flatten(io_lib:format("register/listen error: ~p", [Reason])) ++ "\n");
report_start_error(true, Reason) ->
    erlang:display_string(stdout, proto_text("register/listen error: ")),
    erlang:display(Reason).

proto_error(false, Text) ->
    error_logger:info_msg(proto_text(Text));
proto_error(true, Text) ->
    erlang:display_string(proto_text(Text)).

%% `net_kernel:proto_error/3` text for the first `-proto_dist` protocol
%% (`net_kernel:proto_dist_argument/0`).
proto_text(Text) ->
    Proto = case init:get_argument(proto_dist) of
                {ok, [[P | _] | _]} -> P;
                _ -> "inet_tcp"
            end,
    "Protocol '" ++ Proto ++ "': " ++ Text.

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
%% surrogate must stay free to answer while the dial is in flight. Like OTP's
%% setup processes, every helper is linked to this process, so one still in
%% flight when `net_kernel` stops dies with it and never answers (OTP's
%% `terminate/2` leaves pending connect calls unanswered).
%%
%% OTP reference: `lib/kernel/src/net_kernel.erl` `connect_node/1` ->
%% `handle_call({connect, _, Node}, ...)` -> `setup/5`.
handle_call({connect, _Type, Node}, From, State) when is_atom(Node) ->
    _ = spawn_link(fun() ->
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
    _ = spawn_link(fun() -> dreamvm_internal:cookie_reply(Id, handshake_cookie(Node)) end),
    {noreply, State};
%% A dial asks where its peer listens. As in OTP, a setup-check process first asks
%% the protocol whether it can reach the node (`net_kernel.erl:2338`,
%% `inet_tcp_dist:fam_select/2`), and only then does a setup process resolve the
%% address it connects to (`inet_tcp_dist:do_setup/7`). Neither runs in
%% `net_kernel`, so a slow `epmd_module` stalls only that dial, whose connect
%% deadline then fails it.
handle_info({dreamvm_address_request, Id, Node}, State) ->
    _ = spawn_link(fun() ->
                           case selectable(Node) of
                               true ->
                                   %% Linked to this check process, which waits
                                   %% for it, so it too dies with `net_kernel`.
                                   {_, M} = spawn_opt(
                                              fun() ->
                                                      dreamvm_internal:address_reply(
                                                        Id, peer_address(Node))
                                              end, [link, monitor]),
                                   receive {'DOWN', M, process, _, _} -> ok end;
                               false ->
                                   dreamvm_internal:address_reply(Id, error)
                           end
                   end),
    {noreply, State};
handle_info(_Msg, State) ->
    {noreply, State}.

%% `inet_tcp_dist:fam_select/2` (`inet_tcp_dist.erl:69`).
selectable(Node) ->
    try dist_util:split_node(Node) of
        {node, Name, Host} ->
            case call_epmd_function(net_kernel:epmd_module(), address_please,
                                    [Name, Host, inet]) of
                {ok, _Addr} -> true;
                {ok, _Addr, _Port, _Creation} -> true;
                _ -> false
            end;
        _ ->
            false
    catch
        _:_ -> false
    end.

%% `inet_tcp_dist:fam_setup/4` (`inet_tcp_dist.erl:452`): the `epmd_module`'s
%% `address_please/3` answers the address and port, or an address whose port
%% `port_please/2` then answers. Any other answer, or a failing call, leaves the
%% node unreachable.
peer_address(Node) ->
    try
        [Name, Host] = string:split(atom_to_list(Node), "@"),
        EpmdMod = net_kernel:epmd_module(),
        case call_epmd_function(EpmdMod, address_please, [Name, Host, inet]) of
            {ok, Ip, TcpPort, _Version} ->
                {ok, Ip, TcpPort};
            {ok, Ip} ->
                case EpmdMod:port_please(Name, Ip) of
                    {port, TcpPort, _Version} -> {ok, Ip, TcpPort};
                    _ -> error
                end;
            _ ->
                error
        end
    catch
        _:_ -> error
    end.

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

%% `net_kernel:terminate/2` (`net_kernel.erl:1376`) clears the dynamic name.
terminate(_Reason, dynamic) ->
    _ = dreamvm_internal:stop_distribution(),
    erts_internal:dynamic_node_name(false);
terminate(_Reason, _State) ->
    erts_internal:dynamic_node_name(false).

code_change(_OldVsn, State, _Extra) ->
    {ok, State}.

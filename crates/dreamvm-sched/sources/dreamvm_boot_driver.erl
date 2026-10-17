%% DREAM-shipped boot-script driver, in BEAM.
%%
%% Mirrors the role OTP `init.erl::do_boot/2` plays: walk a parsed
%% boot-script as Erlang code, applying `primLoad`/`kernelProcess`/`apply`
%% directives in order, with `trap_exit = true` so a linked-process exit
%% during boot becomes an EXIT message rather than killing the driver.
%%
%% The DREAM `BootExecutor` (in `dreamvm-sched`) used to walk the script
%% in Rust and spawn a fresh process per `apply` directive. That
%% diverged from OTP's "apply inline on do_boot" semantics in two
%% observable ways: `self()` was different per apply, and `trap_exit`
%% was `false` in the apply'd MFA. The empirical Phase 3 loop was on
%% track to surface both as real failures (the moment an apply linked
%% to anything during boot). The driver here closes both: every
%% directive runs in *this* process, `self()` is stable across the
%% whole script, and `trap_exit = true` is set up front.
%%
%% Protocol:
%%   run(Script) where
%%     Script = [Instr]
%%     Instr  = {prim_load, [Module :: atom()]}
%%            | {kernel_process, Server :: atom(), {Mod, Fun, Args}}
%%            | {apply, {Mod, Fun, Args}}
%%            | boot_status_begin | {progress, Info :: term()}
%%
%% Successful boot: the driver returns `ok` (its caller observes a
%% normal exit). Failure: the driver `exit({boot_failed, Reason})` so
%% the Rust executor can extract a typed [`BootExecError`].
%%
%% `Reason` shape mirrors `BootExecError` in
%% `dreamvm-sched/src/boot_executor.rs`:
%%   {prim_load, Module, Reason}
%%      -- code:ensure_loaded(Module) returned {error, Reason}.
%%   {kernel_process, Server, Mod, Fun, Arity, FailReason}
%%      -- the start MFA returned a non-pid/{ok,Pid} value or the start
%%         MFA raised; FailReason is {bad_return, Term} |
%%         {Class, Reason, Stack}.
%%   {apply, Mod, Fun, Arity, {Class, Reason, Stack}}
%%      -- the apply MFA raised; class is error|exit|throw, reason is
%%         the raised term, Stack is the OTP-shaped stacktrace list
%%         (`[{M, F, A, Loc}, ...]`).
%%
%% The three-element catch form (`Class:Reason:Stack`) preserves the
%% stack across the exit envelope so a typed `BootExecError::ApplyFailed`
%% (or `KernelProcess`) carries the originating frame chain back to the
%% caller. Without it, every Phase 3+ iteration that hits a missing BIF
%% inside `gen_server`/`proc_lib`'s start path would surface only the
%% innermost reason atom; the stack names *where* (which OTP module + line)
%% the gap actually lives.
%%
%% Note: `process_flag(trap_exit, true)` is intentional. A linked
%% process exiting *normally* is ignored by BEAM regardless of
%% trap_exit; it matters for abnormal exits propagating during boot
%% (the OTP do_boot equivalent). With trap_exit on, those become
%% messages and the driver keeps walking the script -- matching OTP's
%% behaviour.
-module(dreamvm_boot_driver).

-export([run/1, eval/1, ensure_application_started/1, start_net_kernel/4, start_auth/4, seed_auth_cookie/0, auth_cast/1, auth_info/1, init_it/6, auth_launch_initialization/0, auth_cookie_for_handshake/1]).

%% The public OTP wrapper and net_sup own validation and supervision. Only
%% their concrete transport child uses the existing compiled-native admission.
%% Preserve make_init_opts/1 values rather than interpret startup options twice.
start_net_kernel({local, net_kernel}, net_kernel,
                 #{name := Name, name_domain := Domain,
                   net_ticktime := Ticktime, net_tickintensity := Intensity,
                   dist_listen := Listen, hidden := Hidden}, []) ->
    dreamvm:spawn_native(dreamvm_net_kernel,
                         {Name, Domain, Ticktime, Intensity, Listen, Hidden,
                          net_kernel:epmd_module()}, net_kernel).

%% The original net_sup owns auth's PID/link/start reply. Its native child
%% reads the same cookie capability as BIFs and the transport handshake.
start_auth({local, auth}, auth, [], []) ->
    dreamvm:spawn_native(dreamvm_auth, {}, auth).

%% The selected native provider projects only immutable original launch input.
%% Startup switches to this producer with the complete managed-owner cut.
auth_launch_initialization() -> erlang:nif_error(undef).

%% Keep raw cookie graphs on the actual auth process. The native transport
%% receives only the atom selection or its typed non-atom classification.
auth_cookie_for_handshake(Node) ->
    case whereis(auth) of
        undefined -> absent;
        _ ->
            case auth:get_cookie(Node) of
                Cookie when is_atom(Cookie) -> {cookie, Cookie};
                _ -> invalid
            end
    end.


%% The configured successor uses gen's original proc_lib admission and name
%% ownership, then enters the loaded auth callback loop with its genuine state.
%% This entry is wired only when the complete managed-owner cut is selected.
init_it(Starter, _Parent, {local, auth} = Name, auth,
        {Cookie, Peers}, Options) ->
    State = try
        process_flag(trap_exit, true),
        Table = ets:new(cookies, [protected]),
        true = ets:insert(Table, Peers),
        {state, Cookie, Table}
    catch Class:Reason:Stack ->
        gen:unregister_name(Name),
        erlang:raise(Class, Reason, Stack)
    end,
    proc_lib:init_ack(Starter, {ok, self()}),
    gen_server:enter_loop(auth, Options, State, Name).

%% An unseeded native auth child runs OTP's actual initializer under its own
%% PID. Its temporary private ETS table is withdrawn before readiness.
seed_auth_cookie() ->
    {ok, {state, Cookie, Table}} = auth:init([]),
    try {Cookie, ets:tab2list(Table)}
    after ets:delete(Table)
    end.

auth_cast(Message) ->
    {noreply, undefined} = auth:handle_cast(Message, undefined),
    ok.

%% These original callbacks never inspect auth's private state. Their effects
%% remain under the supervised auth PID and the loaded OTP callback body.
auth_info(M = {F,badcookie,net_kernel,{F,spawn,_,_,_,_}}) -> auth_info_callback(M);
auth_info(M = {F,badcookie,net_kernel,{F,spawn_link,_,_,_,_}}) -> auth_info_callback(M);
auth_info(M = {_,badcookie,ddd_server,_}) -> auth_info_callback(M);
auth_info(M = {_,badcookie,rex,_}) -> auth_info_callback(M);
auth_info(M = {F,badcookie,net_kernel,{'$gen_call',{F,_},{is_auth,_}}}) -> auth_info_callback(M);
auth_info(M = {_,badcookie,_,{{auth_reply,_},_}}) -> auth_info_callback(M);
auth_info({_,badcookie,_,_}) -> erlang:error(not_supported);
auth_info(_) -> ok.

auth_info_callback(Message) ->
    {noreply, undefined} = auth:handle_info(Message, undefined),
    ok.

run(Script) ->
    process_flag(trap_exit, true),
    init_static_nifs(),
    eval_script(Script, whereis(init)).

%% Evaluate one `erl -eval` expression with OTP init's exception semantics.
%% `erl_eval:eval_str/1` catches evaluation failures and returns `{error,
%% String}`; a boot-script apply deliberately discards ordinary return values,
%% so using it here turned every unhandled `-eval` exception into a successful
%% boot followed by an infinite no-shell serve loop. OTP's `init:start_it/1`
%% scans/parses/evaluates directly and re-raises, causing the node to exit 1.
eval(Bin) when is_binary(Bin) ->
    try
        {ok, Tokens, _} = erl_scan:string(binary_to_list(Bin)),
        Tokens1 = case lists:reverse(Tokens) of
            [{dot, _} | _] -> Tokens;
            Reversed -> lists:reverse([{dot, erl_anno:new(1)} | Reversed])
        end,
        {ok, Expressions} = erl_parse:parse_exprs(Tokens1),
        {value, _Value, _Bindings} =
            erl_eval:exprs(Expressions, erl_eval:new_bindings()),
        ok
    catch
        Class:Reason:Stack ->
            Message = [<<"Error! Failed to eval: ">>, Bin, <<"\r\n\r\n">>],
            erlang:display_string(stderr,
                                  binary_to_list(iolist_to_binary(Message))),
            erlang:raise(Class, Reason, Stack)
    end.

%% Run OTP's static socket initialization before the boot script. The
%% selected private NIFs supply the real support tables; prim_socket publishes
%% them through persistent_term. A minimal bootstrap may omit the module,
%% but a loaded module's initialization failure must retain its BEAM stack.
init_static_nifs() ->
    case code:ensure_loaded(prim_socket) of
        {module, prim_socket} ->
            case erlang:whereis(socket_registry) of
                undefined ->
                    handle_apply(prim_socket, on_load, []),
                    init_static_nif(prim_net);
                _Pid ->
                    %% on_load spawns the registry unconditionally. Repair an
                    %% incomplete earlier initialization through init instead.
                    case persistent_term:get({prim_socket, protocols}, undefined) of
                        undefined -> handle_apply(prim_socket, init, []);
                        _Protocols -> ok
                    end
            end;
        {error, nofile} ->
            ok;
        {error, Reason} ->
            exit({boot_failed, {prim_load, prim_socket, Reason}})
    end.

init_static_nif(Mod) ->
    try
        case code:ensure_loaded(Mod) of
            {module, Mod} ->
                _ = Mod:on_load(),
                ok;
            {error, _} ->
                ok
        end
    catch
        _:_ ->
            ok
    end.

eval_script([], _Init) ->
    ok;
eval_script([boot_status_begin | Rest], Init) ->
    publish_boot_status(Init, begin_boot),
    eval_script(Rest, Init);
eval_script([{progress, Info} | Rest], Init) ->
    publish_boot_status(Init, {progress, Info}),
    eval_script(Rest, Init);
eval_script([{prim_load, Modules} | Rest], Init) ->
    load_modules(Modules),
    eval_script(Rest, Init);
eval_script([{kernel_process, Server, {Mod, Fun, Args}} | Rest], Init) ->
    handle_kernel_process(Server, Mod, Fun, Args, Init),
    eval_script(Rest, Init);
eval_script([{apply, {Mod, Fun, Args}} | Rest], Init) ->
    handle_apply(Mod, Fun, Args),
    eval_script(Rest, Init).

%% The original init relay owns the status. Its monitor observes this
%% driver's actual normal exit, rather than publishing started before return.
%% A standalone executor without an init relay retains its existing behavior.
publish_boot_status(undefined, _Update) -> ok;
publish_boot_status(Init, Update) when is_pid(Init) ->
    Ref = make_ref(),
    Init ! {dreamvm_boot_status, self(), Ref, Update},
    receive
        {dreamvm_boot_status, Ref, ok} -> ok;
        {dreamvm_boot_status, Ref, {error, Reason}} ->
            exit({boot_failed, {init_status, Reason}})
    end.

load_modules([]) ->
    ok;
load_modules([M | Rest]) ->
    case code:ensure_loaded(M) of
        {module, M} ->
            load_modules(Rest);
        {error, Reason} ->
            exit({boot_failed, {prim_load, M, Reason}})
    end.

handle_kernel_process(Server, Mod, Fun, Args, Init) ->
    Arity = length(Args),
    Res =
        try
            apply(Mod, Fun, Args)
        catch
            Class:Reason:Stack ->
                exit({boot_failed,
                      {kernel_process, Server, Mod, Fun, Arity,
                       {Class, Reason, Stack}}})
        end,
    %% Sanity-check the apply returned a runnable pid; OTP's
    %% `init.erl::start_in_kernel/5` does the same shape match (it expects
    %% the started kernel process to either be a pid or `{ok, Pid}`-shaped).
    %% `ignore` is also valid: OTP's `init.erl::new_kernelpid/3` matches
    %% `{_Name, ignore}` and simply does not record the process (a
    %% kernelProcess may decline to start -- `heart:start/0` returns `ignore`
    %% when `-heart` is not set). Without this clause the no_dot_erlang /
    %% start_clean boot scripts (which list `heart` as a kernelProcess) fail
    %% with `{bad_return, ignore}`.
    %% Registration is the started MFA's own responsibility (gen_server's
    %% `{local, Name}` start arg, etc.) -- OTP's `start_in_kernel` does NOT
    %% double-register, and an explicit `register/2` here would race with
    %% gen_server's internal registration and raise `badarg` (already
    %% registered) every time a kernelProcess is a gen_server with
    %% `{local, Name}`.
    %%
    %% `unlink(Pid)` mirrors `init.erl::start_in_kernel/5`:
    %%     Init ! {self(),started,...},
    %%     receive {Init,ok,Pid} -> unlink(Pid), ok end.
    %% Without it, the gen_server we just `start_link`'d (e.g. logger_server)
    %% remains linked to this driver. When the driver finishes the script
    %% and exits NORMALLY, the link propagates `{'EXIT', Driver, normal}`
    %% into the gen_server's mailbox -- and gen_server's decode_msg
    %% explicitly matches `{'EXIT', Parent, Reason}` and calls terminate.
    %% Result: logger_server stops mid-boot and tears down its named ETS
    %% table, cascading every later `logger_config:get/2` call into badarg.
    case Res of
        {ok, P} when is_pid(P) -> unlink(P), record_kernel_heart(Server, P, Init);
        {ok, P, _Info} when is_pid(P) -> unlink(P), record_kernel_heart(Server, P, Init);
        P when is_pid(P) -> unlink(P), record_kernel_heart(Server, P, Init);
        ignore -> ok;
        Other ->
            exit({boot_failed,
                  {kernel_process, Server, Mod, Fun, Arity,
                   {bad_return, Other}}})
    end.

%% OTP init retains the exact kernel heart PID, independent of its name.
%% Acknowledge its installation in the original relay before boot continues.
record_kernel_heart(heart, Heart, Init) when is_pid(Init) ->
    Monitor = monitor(process, Init),
    Init ! {dreamvm_kernel_heart, self(), Heart},
    receive
        {dreamvm_kernel_heart_recorded, Init} ->
            demonitor(Monitor, [flush]),
            ok;
        {'DOWN', Monitor, process, Init, Reason} ->
            exit({boot_failed, {init_relay, Reason}})
    end;
record_kernel_heart(_Server, _Pid, _Init) ->
    ok.

handle_apply(Mod, Fun, Args) ->
    Arity = length(Args),
    %% OTP `init.erl::eval_script` runs `{apply,{M,F,A}}` directives and
    %% DISCARDS the return value entirely (init.erl:1352-1354 --
    %% `debug(Deb, Apply, fun() -> apply(Mod,Fun,Args) end), eval_script(T,Es)`).
    %% It does NOT inspect the result for `{error, _}`. A permanent application
    %% that fails to start does not crash the node via the boot-script apply
    %% return -- it crashes via the application_master's EXIT propagating to
    %% `application_controller`, which then takes the node down through
    %% `init:crash/2` (DREAM models that as the scheduler's NodeTerminated /
    %% start-type policy). An EMBEDDED release's boot tail is a sequence of
    %% `{apply,{application,start_boot,[App,permanent]}}` directives, and one of
    %% those legitimately returns `{error,{already_started,App}}` (e.g.
    %% `compiler`, started earlier as a dependency); OTP ignores it and boots on.
    %% Treating any `{error,_}` apply return as a fatal `returned_error` (a prior
    %% debugging aid) diverged from OTP and broke embedded-release boot. Match
    %% OTP: discard the return value.
    %%
    %% A RAISED exception is still fatal -- OTP's `apply` in `eval_script` is not
    %% wrapped in a catch, so a raise propagates out of `do_boot` and kills the
    %% boot process (node crash). We catch it only to surface a typed
    %% `BootExecError::ApplyFailed` with the originating stack rather than a bare
    %% emulator abort.
    try apply(Mod, Fun, Args) of
        _Result ->
            ok
    catch
        Class:Reason:Stack ->
            exit({boot_failed,
                  {apply, Mod, Fun, Arity, {Class, Reason, Stack}}})
    end.

%% CLI-requested application startup is an explicit success contract. Ordinary
%% boot-script apply directives retain OTP's return-discarding semantics.
ensure_application_started(Application) ->
    case application:ensure_all_started(Application) of
        {ok, _Started} = Result -> Result;
        {error, Reason} -> erlang:error(Reason)
    end.

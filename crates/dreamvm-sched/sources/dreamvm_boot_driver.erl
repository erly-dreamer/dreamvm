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

-export([run/1, eval/1]).

run(Script) ->
    process_flag(trap_exit, true),
    init_static_nifs(),
    eval_script(Script).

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

%% Mirror `erl_init:start/2`'s static-NIF on_load block, which runs the
%% `prim_socket`/`prim_net` `on_load/0` initialisers *before* the boot
%% script proper. In real ERTS those modules are preloaded, so
%% `erl_init`'s `if_loaded(prim_socket, ...)` guard always fires and
%% `prim_socket:on_load/0` populates the `persistent_term` tables
%% (`{prim_socket, protocols}`, `{prim_socket, options}`, ...) that the
%% `socket` module's encoders consult. DREAM ships its own boot driver and
%% does NOT preload `prim_socket`, so that block never ran: the tables
%% stayed empty and `socket:open(inet, stream, tcp)` bottomed out in a raw
%% `persistent_term:get/1` `badarg` (missing key) instead of the
%% OTP-faithful esock-disabled value.
%%
%% DREAM does not ship the `socket_nif` C NIF, so `erlang:load_nif/2`
%% reports it is unavailable and every `prim_socket:nif_*` falls back to
%% its `erlang:nif_error(notsup)` body -- exactly the OTP "esock support
%% disabled" build. With the tables populated, `socket:open/3` then returns
%% `{error, {invalid, {protocol, _}}}` for a named protocol and `notsup`
%% for the default, matching an esock-disabled OTP node rather than
%% crashing with a bare `badarg`.
%%
%% Unlike `prim_socket`, these are lazy-loaded from the code path in DREAM,
%% so we `code:ensure_loaded/1` first (the analogue of ERTS preloading
%% them) before running `on_load/0`. The whole block is best-effort: a code
%% path without the `socket`/`prim_socket` modules, or an `on_load` that
%% raises, must not abort the boot -- so each step is wrapped and its
%% failure swallowed (the `socket` surface then stays at its
%% pre-initialisation behaviour, which is no worse than before).
init_static_nifs() ->
    %% Idempotency guard. In real ERTS `erl_init:start/2` runs this block
    %% exactly once, before the boot script. DREAM's boot path can re-enter
    %% `run/1` (interactive kernel boot then the escript/-eval run), and
    %% `prim_socket:on_load/0` spawns the `socket_registry` system process
    %% *unconditionally* (it has no internal guard -- it relies on being
    %% called once). Re-running it would spawn duplicate registries that
    %% immediately crash on `erlang:register(socket_registry, _)` (name
    %% already taken), emitting a spurious emulator crash report on every
    %% boot. `whereis(socket_registry)` is the registry's liveness signal:
    %% once the first `on_load` registered it, skip the whole block.
    case erlang:whereis(socket_registry) of
        undefined ->
            init_static_nif(prim_socket),
            init_static_nif(prim_net),
            ok;
        _Pid ->
            ok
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

eval_script([]) ->
    ok;
eval_script([{prim_load, Modules} | Rest]) ->
    load_modules(Modules),
    eval_script(Rest);
eval_script([{kernel_process, Server, {Mod, Fun, Args}} | Rest]) ->
    handle_kernel_process(Server, Mod, Fun, Args),
    eval_script(Rest);
eval_script([{apply, {Mod, Fun, Args}} | Rest]) ->
    handle_apply(Mod, Fun, Args),
    eval_script(Rest).

load_modules([]) ->
    ok;
load_modules([M | Rest]) ->
    case code:ensure_loaded(M) of
        {module, M} ->
            load_modules(Rest);
        {error, Reason} ->
            exit({boot_failed, {prim_load, M, Reason}})
    end.

handle_kernel_process(Server, Mod, Fun, Args) ->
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
        {ok, P} when is_pid(P) -> unlink(P), ok;
        {ok, P, _Info} when is_pid(P) -> unlink(P), ok;
        P when is_pid(P) -> unlink(P), ok;
        ignore -> ok;
        Other ->
            exit({boot_failed,
                  {kernel_process, Server, Mod, Fun, Arity,
                   {bad_return, Other}}})
    end.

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

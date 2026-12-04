%% DREAM's boot-time extensions to an OTP boot.
%%
%% The launcher passes `-s dreamvm_boot start App...` (an `erl`-family tool) or
%% `-s dreamvm_boot daemon App...` (`dreamvm daemon`) ahead of the command
%% line's own `-s`, `-run` and `-eval` instructions, so OTP's `init` runs it
%% after the boot script (`init:start_em/1`), exactly as it runs any `-s`:
%% a failure here is a boot failure, reported by `init` itself.
%%
%% A `-sname`/`-name` boot whose kernel started no `net_sup` gets the bare
%% `net_kernel`, which binds and registers the node through the `epmd_module`
%% as `net_sup` would have. `daemon` adds the `dream_ring_buffer` logger
%% handler when `logger` runs, which routes every event into the Rust ring
%% buffer and `tracing` bridge alongside OTP's own `default` handler. An
%% `erl`-family tool leaves it out, so its log output is OTP's alone. Both then
%% start the `dreamvm.toml [project] start_apps` and `--start` applications in order
%% with their dependencies.
%%
%% Once those applications run, `boot/2` lifts the boot-script JIT suppression
%% (`dreamvm_internal:boot_script_done/0`) before any user `-s`, `-run`, `-eval`
%% or `run_entry` instruction runs, and if `init` already reports `started` (as
%% after a standard boot script's `{progress, started}`), records readiness
%% synchronously without spawning a transient process; otherwise a watcher awaits
%% `started` first (`init:boot_loop/2`, `init:do_boot/3`).
%%
%% `dreamvm run` ends the start instructions with `-s dreamvm_boot run_entry`, so
%% its entry function runs where `init` runs `-run` and `-eval`: in init's boot
%% process, after the instructions before it and before the boot process
%% exits, which `init:get_status/0` reports as `started`. The runtime starts `call_entry/3`, which hands the entry to that
%% process and returns its result.
-module(dreamvm_boot).
-export([start/0, start/1, daemon/0, daemon/1, await_started/0, run_entry/0, call_entry/3,
         snapshot_barrier/0, snapshot_barrier/1, await_snapshot_ready/0,
         run_cached_elixir/3, run_cached_erl/3]).

%% `init` calls `start/0` and `daemon/0` for an instruction with no applications.
start() ->
    start([]).

start(Applications) ->
    boot(Applications, false).

daemon() ->
    daemon([]).

daemon(Applications) ->
    boot(Applications, true).

boot(Applications, RingBuffer) ->
    case whereis(net_kernel) =:= undefined andalso named_boot() of
        true -> _ = dreamvm_net_kernel:start_link();
        false -> ok
    end,
    %% A boot script without `kernel` (`-boot` of a custom script) has no logger.
    case RingBuffer andalso whereis(logger) =/= undefined of
        true -> ok = logger:add_handler(dream_ring_buffer, dreamvm_log_handler, #{});
        false -> ok
    end,
    lists:foreach(fun ensure_started/1, Applications),
    ok = dreamvm_internal:boot_script_done(),
    case init_is_started() of
        true -> ok = dreamvm_internal:boot_started();
        false -> _ = spawn(fun announce_started/0)
    end,
    ok.

init_is_started() ->
    whereis(init) =/= undefined andalso
        case init:get_status() of
            {started, _} -> true;
            {_, started} -> true;
            _ -> false
        end.

named_boot() ->
    init:get_argument(sname) =/= error orelse init:get_argument(name) =/= error.

announce_started() ->
    await_started(),
    ok = dreamvm_internal:boot_started().

%% Returns once `init` reports `started`, for a launcher that runs work on the booted node.
%% It may run before `erl_init` has registered `init`.
await_started() ->
    case whereis(init) of
        undefined ->
            receive after 1 -> ok end,
            await_started();
        _ ->
            case init:notify_when_started(self()) of
                started -> ok;
                ok -> receive {init, started} -> ok end
            end
    end.

%% Runs `dreamvm run`'s entry in init's boot process (`init:start_em/1`). The
%% caller registers itself until it has the boot process, so the entry runs with
%% no name of DREAM's registered.
run_entry() ->
    Caller = await_registered(dreamvm_run_caller),
    Caller ! {dreamvm_run_entry, self()},
    receive
        {dreamvm_run, Caller, Module, Function, Args} ->
            Result =
                try
                    {value, apply(Module, Function, Args)}
                catch
                    Class:Reason:Stacktrace -> {raise, Class, Reason, Stacktrace}
                end,
            Caller ! {dreamvm_run_result, self(), Result},
            ok
    end.

%% Hands the entry to `run_entry/0` and returns or raises what it did.
call_entry(Module, Function, Args) ->
    true = register(dreamvm_run_caller, self()),
    Boot = receive {dreamvm_run_entry, Pid} -> Pid end,
    true = unregister(dreamvm_run_caller),
    Monitor = monitor(process, Boot),
    Boot ! {dreamvm_run, self(), Module, Function, Args},
    receive
        {dreamvm_run_result, Boot, {value, Value}} ->
            demonitor(Monitor, [flush]),
            Value;
        {dreamvm_run_result, Boot, {raise, Class, Reason, Stacktrace}} ->
            demonitor(Monitor, [flush]),
            erlang:raise(Class, Reason, Stacktrace);
        {'DOWN', Monitor, process, Boot, Reason} ->
            exit(Reason)
    end.

await_registered(Name) ->
    case whereis(Name) of
        undefined ->
            receive after 1 -> ok end,
            await_registered(Name);
        Pid ->
            Pid
    end.

ensure_started(Application) ->
    case application:ensure_all_started(Application) of
        {ok, _Started} -> ok;
        {error, Reason} -> erlang:error(Reason)
    end.

%% --- Boot-snapshot capture & cached restore entrypoints --------------------

snapshot_barrier() ->
    snapshot_barrier([otp]).

snapshot_barrier([elixir]) ->
    {ok, _} = application:ensure_all_started(elixir),
    _ = case code:ensure_loaded('Elixir.Logger') of
        {module, _} -> application:start(logger);
        {error, _} -> ok
    end,
    ok = dreamvm_internal:boot_script_done(),
    ok;
snapshot_barrier([_Other]) ->
    ok = dreamvm_internal:boot_script_done(),
    ok;
snapshot_barrier([]) ->
    snapshot_barrier([otp]).

%% Awaits full `init` completion (`{started, _}`) and marks `boot_started`, so
%% the caller knows it is safe to capture the snapshot.  It does not touch the
%% registered `init` authority: installing `init_proxy_loop/2` under the
%% registered name `init` is a separate phase that only a cached restore
%% performs (`set_proxy_init_args/2`), so restored runs can rebind `init` flags
%% and plain arguments cleanly.
await_snapshot_ready() ->
    await_started(),
    wait_init_status_started(),
    ok = dreamvm_internal:boot_started(),
    ok.

wait_init_status_started() ->
    case init:get_status() of
        {started, _} -> ok;
        _ ->
            receive after 1 -> ok end,
            wait_init_status_started()
    end.

init_proxy_loop(RealInit, ArgsOverride) ->
    receive
        {From, {set_init_args, RawFlags, PlainBins}} when is_pid(From) ->
            FormattedFlags = [{Flag, [b2s(V) || V <- Vals]} || {Flag, Vals} <- RawFlags],
            From ! {init_proxy, ok},
            init_proxy_loop(RealInit, {FormattedFlags, PlainBins});
        {From, get_plain_arguments} when is_pid(From), ArgsOverride =/= undefined ->
            {_Flags, PlainBins} = ArgsOverride,
            From ! {init, PlainBins},
            init_proxy_loop(RealInit, ArgsOverride);
        {From, get_arguments} when is_pid(From), ArgsOverride =/= undefined ->
            {Flags, _PlainBins} = ArgsOverride,
            From ! {init, Flags},
            init_proxy_loop(RealInit, ArgsOverride);
        {From, {get_argument, Arg}} when is_pid(From), ArgsOverride =/= undefined ->
            {Flags, _PlainBins} = ArgsOverride,
            Reply = case lookup_flag(Arg, Flags) of
                [] -> error;
                Matches -> {ok, Matches}
            end,
            From ! {init, Reply},
            init_proxy_loop(RealInit, ArgsOverride);
        {stop, _Reason} = StopMsg ->
            RealInit ! StopMsg,
            init_proxy_loop(RealInit, ArgsOverride);
        Msg ->
            RealInit ! Msg,
            init_proxy_loop(RealInit, ArgsOverride)
    end.

lookup_flag(Arg, Flags) ->
    [Vals || {Flag, Vals} <- Flags, Flag =:= Arg].

set_proxy_init_args(RawFlags, PlainBins) ->
    RealInit = await_registered(init),
    FormattedFlags = [{Flag, [b2s(V) || V <- Vals]} || {Flag, Vals} <- RawFlags],
    Self = self(),
    Proxy = spawn(fun() ->
        true = unregister(init),
        true = register(init, self()),
        Self ! {init_proxy_ready, self()},
        init_proxy_loop(RealInit, {FormattedFlags, PlainBins})
    end),
    receive
        {init_proxy_ready, Proxy} -> ok
    end.

set_group_leader_user() ->
    case whereis(user) of
        undefined -> ok;
        P when is_pid(P) -> erlang:group_leader(P, self()), ok
    end.

b2s(Bin) when is_binary(Bin) ->
    try unicode:characters_to_list(Bin, file:native_name_encoding())
    catch _:_ -> binary_to_list(Bin)
    end;
b2s(Atom) when is_atom(Atom) -> atom_to_list(Atom);
b2s(L) when is_list(L) -> L.

b2s_utf8(Bin) when is_binary(Bin) ->
    case unicode:characters_to_binary(Bin, utf8) of
        Out when is_binary(Out) -> Out;
        _ -> Bin
    end.

b2a(Bin) when is_binary(Bin) ->
    binary_to_atom(Bin, file:native_name_encoding());
b2a(Atom) when is_atom(Atom) -> Atom;
b2a(L) when is_list(L) -> list_to_atom(L).

%% Restores CLI arguments on a cached Elixir boot snapshot and executes either a cached
%% `-e` module, compiles/caches an `-e` expression whose AST passes the cache
%% eligibility gate (`is_safe_eval_ast/1`), or runs `Elixir.Kernel.CLI:main/1`.
run_cached_elixir(RawFlags, PlainBins, EvalSpec) ->
    ok = set_proxy_init_args(RawFlags, PlainBins),
    ok = ensure_noshell_stdin(RawFlags),
    ok = application:set_env(elixir, ansi_enabled, prim_tty:isatty(stdout) == true),
    set_group_leader_user(),
    case EvalSpec of
        none ->
            'Elixir.Kernel.CLI':main(init:get_plain_arguments());
        {cached_eval, ModAtom, BeamBin, PostArgvBins, ExprBin, TmpPathBin, FinalPathBin} ->
            case code:load_binary(ModAtom, "nofile", BeamBin) of
                {module, ModAtom} ->
                    run_cached_eval_module(ModAtom, PostArgvBins);
                {error, _} ->
                    %% Replace the refused entry through the atomic publish
                    %% path. Another run may already have replaced the name
                    %% this run read, so it is never unlinked here.
                    compile_and_cache_eval(ExprBin, ModAtom, PostArgvBins, TmpPathBin, FinalPathBin)
            end;
        {compile_and_cache_eval, ExprBin, ModAtom, PostArgvBins, TmpPathBin, FinalPathBin} ->
            compile_and_cache_eval(ExprBin, ModAtom, PostArgvBins, TmpPathBin, FinalPathBin)
    end.

compile_and_cache_eval(ExprBin, ModAtom, PostArgvBins, TmpPathBin, FinalPathBin) ->
    case try_compile_eval_module(ExprBin, ModAtom) of
        {ok, BeamBin} ->
            _ = write_eval_cache_file(TmpPathBin, FinalPathBin, BeamBin),
            run_cached_eval_module(ModAtom, PostArgvBins);
        fallback ->
            'Elixir.Kernel.CLI':main(init:get_plain_arguments())
    end.

run_cached_eval_module(ModAtom, PostArgvBins) ->
    ArgvStrs = [b2s_utf8(B) || B <- PostArgvBins],
    ok = 'Elixir.System':argv(ArgvStrs),
    'Elixir.Kernel.CLI':run(fun(_) ->
        try
            _ = ModAtom:run(),
            ok
        catch
            Class:Reason:Stack ->
                CleanStack = rewrite_eval_cache_stack(Stack, ModAtom),
                erlang:raise(Class, Reason, CleanStack)
        end
    end).

rewrite_eval_cache_stack(Stack, ModAtom) ->
    lists:map(
        fun({M, run, 0, Meta}) when M =:= ModAtom ->
                {elixir_eval, '__FILE__', 1, Meta};
           (Frame) ->
                Frame
        end,
        Stack
    ).

%% Snapshot capture boots with `-noshell -noinput` so `prim_tty` leaves its stdin
%% reader unspawned. When a restored run did not select `-noinput` (last `-noshell`
%% vs `-noinput` flag wins, matching `user_sup`), switch `user_drv` to `cooked`
%% input and synchronize `user` (`group`) before user code reads stdin.
ensure_noshell_stdin(RawFlags) ->
    case wants_stdin_cooked(RawFlags, true) of
        true ->
            case whereis(user_drv) of
                undefined -> ok;
                _ ->
                    _ = user_drv:start_shell(#{initial_shell => noshell, input => cooked}),
                    case whereis(user) of
                        undefined -> ok;
                        UserPid when is_pid(UserPid) -> _ = io:getopts(UserPid), ok
                    end
            end;
        false ->
            ok
    end.

wants_stdin_cooked([], Acc) ->
    Acc;
wants_stdin_cooked([{noshell, _} | Rest], _Acc) ->
    wants_stdin_cooked(Rest, true);
wants_stdin_cooked([{noinput, _} | Rest], _Acc) ->
    wants_stdin_cooked(Rest, false);
wants_stdin_cooked([_ | Rest], Acc) ->
    wants_stdin_cooked(Rest, Acc).

%% The paths arrive as the cache directory's native bytes; binary file names
%% reach the file system unchanged, whatever their encoding.
write_eval_cache_file(TmpPath, FinalPath, BeamBin) ->
    case file:write_file(TmpPath, BeamBin, [raw]) of
        ok ->
            case file:rename(TmpPath, FinalPath) of
                ok -> ok;
                _ -> _ = file:delete(TmpPath), error
            end;
        _ ->
            _ = file:delete(TmpPath),
            error
    end.

try_compile_eval_module(ExprBin, ModAtom) ->
    try
        case 'Elixir.Code':string_to_quoted(ExprBin, [{file, <<"nofile">>}, {columns, true}]) of
            {ok, Ast} ->
                case is_safe_eval_ast(Ast) of
                    true ->
                        Wrapped = {defmodule, [{line, 1}], [
                            ModAtom,
                            [{do, {def, [{line, 1}], [{run, [{line, 1}], []}, [{do, Ast}]]}}]
                        ]},
                        {Compiled, Diagnostics} = 'Elixir.Code':with_diagnostics(
                            [{log, false}],
                            fun() ->
                                try {ok, 'Elixir.Code':compile_quoted(Wrapped, <<"nofile">>)}
                                catch _:_ -> {error, compile_failed}
                                end
                            end
                        ),
                        case {Compiled, Diagnostics} of
                            {{ok, [{ModAtom, BeamBin}]}, []} when is_binary(BeamBin) ->
                                {ok, BeamBin};
                            _ ->
                                fallback
                        end;
                    false ->
                        fallback
                end;
            _ ->
                fallback
        end
    catch
        _:_ -> fallback
    end.

is_safe_eval_ast({Form, _Meta, _Args})
  when Form =:= defmodule; Form =:= defprotocol; Form =:= defimpl;
       Form =:= def; Form =:= defp; Form =:= defmacro; Form =:= defmacrop;
       Form =:= defguard; Form =:= defguardp; Form =:= defstruct;
       Form =:= defexception; Form =:= defdelegate; Form =:= defoverridable;
       Form =:= import; Form =:= require; Form =:= use; Form =:= alias;
       Form =:= '@'; Form =:= '__MODULE__'; Form =:= '__ENV__';
       Form =:= '__CALLER__'; Form =:= '__STACKTRACE__'; Form =:= '__DIR__';
       Form =:= quote; Form =:= unquote; Form =:= unquote_splicing;
       Form =:= super; Form =:= 'var!' ->
    false;
is_safe_eval_ast({Form, _Meta, Args}) when is_atom(Form) ->
    is_safe_eval_ast(Args);
is_safe_eval_ast({A, B}) ->
    is_safe_eval_ast(A) andalso is_safe_eval_ast(B);
is_safe_eval_ast([H | T]) ->
    is_safe_eval_ast(H) andalso is_safe_eval_ast(T);
is_safe_eval_ast([]) ->
    true;
is_safe_eval_ast(Atom) when is_atom(Atom) ->
    true;
is_safe_eval_ast(Num) when is_number(Num) ->
    true;
is_safe_eval_ast(Bin) when is_binary(Bin) ->
    true;
is_safe_eval_ast(Tuple) when is_tuple(Tuple) ->
    is_safe_eval_ast(tuple_to_list(Tuple));
is_safe_eval_ast(_Other) ->
    false.

%% Restores CLI arguments on a cached OTP boot snapshot and executes `-s`, `-run`, `-eval`
%% start instructions in exact `init:start_em/1` order.
%%
%% The "Runtime terminating during boot" formatting below covers only the
%% start instructions (`run_erl_instructions/1`).  A failure in the preceding
%% proxy/stdin setup crashes the boot process without that formatting, and
%% nothing observes that exit: the launcher discards the background MFA's PID
%% and only waits for the VM's halt or stop afterwards.
run_cached_erl(RawFlags, PlainBins, Instructions) ->
    ok = set_proxy_init_args(RawFlags, PlainBins),
    ok = ensure_noshell_stdin(RawFlags),
    try
        run_erl_instructions(Instructions)
    catch
        Class:Reason:Stacktrace ->
            ErrTerm = case Class of
                error -> {Reason, Stacktrace};
                throw -> {{nocatch, Reason}, Stacktrace};
                exit -> Reason
            end,
            Msg = "Runtime terminating during boot (" ++
                erts_internal:term_to_string(ErrTerm, 32768) ++ ")",
            erlang:halt(Msg)
    end.

run_erl_instructions([]) ->
    ok;
run_erl_instructions([Instr | Rest]) ->
    set_group_leader_user(),
    run_erl_one(Instr),
    run_erl_instructions(Rest).

run_erl_one({s, Mod, Fun, ArgBins}) ->
    Args = case ArgBins of
        [] -> [];
        _ -> [[b2a(A) || A <- ArgBins]]
    end,
    run_erl_apply(Mod, Fun, Args);
run_erl_one({terminal_s, Mod, Fun, ArgBins}) ->
    Args = [[b2s(A) || A <- ArgBins]],
    run_erl_apply(Mod, Fun, Args);
run_erl_one({run, Mod, Fun, ArgBins}) ->
    Args = case ArgBins of
        [] -> [];
        _ -> [[b2s(A) || A <- ArgBins]]
    end,
    run_erl_apply(Mod, Fun, Args);
run_erl_one({eval, ExprBin}) ->
    Str = b2s(ExprBin),
    try
        {ok, Ts, _} = erl_scan:string(Str),
        Ts1 = case lists:reverse(Ts) of
            [{dot, _} | _] -> Ts;
            TsR -> lists:reverse([{dot, erl_anno:new(1)} | TsR])
        end,
        {ok, Expr} = erl_parse:parse_exprs(Ts1),
        {value, _Value, _Bs} = erl_eval:exprs(Expr, erl_eval:new_bindings()),
        ok
    catch
        E:R:ST ->
            Message = [<<"Error! Failed to eval: ">>, ExprBin, <<"\r\n\r\n">>],
            erlang:display_string(binary_to_list(iolist_to_binary(Message))),
            erlang:raise(E, R, ST)
    end.

run_erl_apply(M, F, Args) ->
    case code:ensure_loaded(M) of
        {module, M} ->
            try apply(M, F, Args)
            catch
                error:undef:ST ->
                    case erlang:function_exported(M, F, length(Args)) of
                        false ->
                            Msg = ["Error! ", atom_to_binary(M), ":", atom_to_list(F),
                                   "/", integer_to_list(length(Args)), " is not exported.\r\n\r\n"],
                            erlang:display_string(binary_to_list(iolist_to_binary(Msg)));
                        true ->
                            ok
                    end,
                    erlang:raise(error, undef, ST)
            end;
        Error ->
            exit({'cannot load', M, Error})
    end.

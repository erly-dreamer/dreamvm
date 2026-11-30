%% Calling a fun whose module has no current code (beam_common.c `call_fun`).
%%
%% A fun decoded from its external form names its module, index and uniq. When
%% the module has no current code, ERTS calls the process's error handler,
%% `error_handler:undefined_lambda(Module, Fun, Args)`, which autoloads the
%% module and applies the fun, or raises `undef` with `{Fun, Args, []}` as the
%% top frame. A module that is loaded but does not define the fun gives
%% `badfun`, and a missing error handler gives `undef` directly. The fun's arity
%% is checked first. `undefined_lambda_absent` names a module that is never on
%% the code path: its funs are `undefined_lambda_target`'s with the module atom
%% rewritten (all three names are 23 bytes, so the encoding stays valid).
-module(undefined_lambda_probe).
-export([run/0]).

run() ->
    Bin = target_fun_binary(),
    Absent = binary_to_term(rename(Bin, <<"undefined_lambda_absent">>)),
    true = code:ensure_loaded(undefined_lambda_loaded) =:= {module, undefined_lambda_loaded},
    Foreign = binary_to_term(rename(Bin, <<"undefined_lambda_loaded">>)),
    Rows = [{absent_call, outcome(fun() -> Absent() end)},
            {absent_apply, outcome(fun() -> erlang:apply(Absent, []) end)},
            {absent_badarity, outcome(fun() -> Absent(1) end)},
            {absent_spawned, spawned(Absent)},
            {absent_no_handler, no_handler(Absent)},
            {foreign_call, outcome(fun() -> Foreign() end)},
            {target_unloaded, erlang:module_loaded(undefined_lambda_target)},
            {target_spawned, scratch(fun() ->
                                         Exit = spawned(binary_to_term(Bin)),
                                         {Exit, erlang:module_loaded(undefined_lambda_target)}
                                 end)}],
    unload_target(),
    Target = binary_to_term(Bin),
    Rows ++ [{target_call, outcome(fun() -> Target() end)},
             {target_loaded, erlang:module_loaded(undefined_lambda_target)}].

%% The target's fun in external form, with the target unloaded and purged once
%% the process that made the fun has gone.
target_fun_binary() ->
    Self = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
                                       Self ! {bin, term_to_binary(undefined_lambda_target:make(7))}
                               end),
    Bin = receive
        {bin, B} -> B;
        {'DOWN', Ref, process, Pid, Early} -> error({worker_exited_early, Early})
    after 10000 -> error(worker_timeout)
    end,
    receive {'DOWN', Ref, process, Pid, normal} -> ok
    after 10000 -> error(worker_exit_timeout)
    end,
    unload_target(),
    Bin.

unload_target() ->
    true = code:delete(undefined_lambda_target),
    _ = code:purge(undefined_lambda_target),
    false = erlang:module_loaded(undefined_lambda_target).

%% Runs `Thunk` in a process of its own, so no target fun stays on this
%% process's heap to block the next purge.
scratch(Thunk) ->
    Self = self(),
    {Pid, Ref} = spawn_monitor(fun() -> Self ! {scratch, Thunk()} end),
    Result = receive
        {scratch, R} -> R;
        {'DOWN', Ref, process, Pid, Early} -> error({worker_exited_early, Early})
    after 10000 -> error(worker_timeout)
    end,
    receive {'DOWN', Ref, process, Pid, normal} -> ok
    after 10000 -> error(worker_exit_timeout)
    end,
    Result.

rename(Bin, Name) ->
    binary:replace(Bin, <<"undefined_lambda_target">>, Name, [global]).

outcome(Thunk) ->
    try Thunk() of
        Value -> {ok, Value}
    catch
        Class:Reason:Stack -> {Class, Reason, top(Stack)}
    end.

%% The frames that error_handler and call_fun put on top of the caller's.
top(Stack) -> lists:sublist(Stack, 2).

spawned(Fun) ->
    {Pid, Ref} = spawn_monitor(Fun),
    receive
        {'DOWN', Ref, process, Pid, {Reason, Stack}} -> {Reason, top(Stack)};
        {'DOWN', Ref, process, Pid, Reason} -> Reason
    end.

no_handler(Fun) ->
    Self = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
                                       process_flag(error_handler, undefined_lambda_no_handler),
                                       Self ! {no_handler, outcome(fun() -> Fun() end)}
                               end),
    Outcome = receive
        {no_handler, O} -> O;
        {'DOWN', Ref, process, Pid, Early} -> error({worker_exited_early, Early})
    after 10000 -> error(worker_timeout)
    end,
    receive {'DOWN', Ref, process, Pid, normal} -> ok
    after 10000 -> error(worker_exit_timeout)
    end,
    Outcome.

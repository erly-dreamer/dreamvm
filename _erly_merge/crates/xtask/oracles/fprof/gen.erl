#!/usr/bin/env escript
%%! -noshell
main([Scenario, DestFile]) ->
    run(list_to_atom(Scenario), DestFile),
    ok.

run(exception_throw, DestFile) ->
    Stage = filename:dirname(DestFile),
    StagedTrace = filename:join(Stage, "fprof.trace"),
    Forms = exception_worker_forms(),
    {ok, fprof_exception_worker, Bin, _Warnings} =
        compile:forms(Forms, [return]),
    {module, fprof_exception_worker} =
        code:load_binary(fprof_exception_worker,
                         "fprof_exception_worker.erl", Bin),
    %% fprof:trace/1 does not expose the exception_trace breakpoint
    %% mechanism. `exception_from` events are produced when a function
    %% is traced with a match spec carrying the {exception_trace}
    %% action -- they are NOT controlled by an erlang:trace/3 flag.
    %% We start fprof normally, then install match specs with
    %% {exception_trace} on the functions we want to observe raising.
    ok = fprof:trace([start, {file, StagedTrace}, {procs, all}]),
    %% Match spec: [{'_', [], [{exception_trace}]}] -- trace all calls
    %% to these functions AND capture any exception they propagate out.
    MS = [{'_', [], [{exception_trace}]}],
    erlang:trace_pattern({fprof_exception_worker, throw_it, 0}, MS, [local]),
    erlang:trace_pattern({fprof_exception_worker, error_it, 0}, MS, [local]),
    ok = fprof_exception_worker:run(),
    ok = fprof:trace([stop]),
    %% Clean up trace patterns so they do not leak into the next run.
    erlang:trace_pattern({fprof_exception_worker, throw_it, 0},
                         false, [local]),
    erlang:trace_pattern({fprof_exception_worker, error_it, 0},
                         false, [local]),
    case StagedTrace =:= DestFile of
        true  -> ok;
        false -> ok = file:rename(StagedTrace, DestFile)
    end,
    ok;

run(prime_fold_typical, DestFile) ->
    Stage = filename:dirname(DestFile),
    StagedTrace = filename:join(Stage, "fprof.trace"),
    %% Build the worker module dynamically so the fixture is
    %% reproducible without committing source code separately.
    Forms = worker_forms(),
    {ok, fprof_worker, Bin, _Warnings} = compile:forms(Forms, [return]),
    {module, fprof_worker} = code:load_binary(fprof_worker, "fprof_worker.erl", Bin),
    %% Trace the worker; fprof:apply runs the function under the
    %% tracer and waits for it to finish.
    ok = fprof:trace([start, {file, StagedTrace}, {procs, all}]),
    Result = fprof_worker:run(),
    ok = fprof:trace([stop]),
    %% Sanity: count_if_prime(1..500) yields 95 primes (incl. 2).
    95 = Result,
    %% Move into place under the destination basename.
    case StagedTrace =:= DestFile of
        true  -> ok;
        false -> ok = file:rename(StagedTrace, DestFile)
    end,
    ok.

worker_forms() ->
    %% A small recursive computation: count primes in 1..500.
    %% Hand-written abstract format so the generator does not
    %% depend on a separate source file.
    [
     {attribute, 1, module, fprof_worker},
     {attribute, 1, export, [{run, 0}]},
     %% run/0 -> lists:foldl(fun count_if_prime/2, 0, lists:seq(1, 500)).
     {function, 2, run, 0,
      [{clause, 2, [], [],
        [{call, 2,
          {remote, 2, {atom, 2, lists}, {atom, 2, foldl}},
          [{'fun', 2, {function, count_if_prime, 2}},
           {integer, 2, 0},
           {call, 2,
            {remote, 2, {atom, 2, lists}, {atom, 2, seq}},
            [{integer, 2, 1}, {integer, 2, 500}]}]}]}]},
     %% count_if_prime(X, Acc) -> case is_prime(X) of true -> Acc+1; _ -> Acc end.
     {function, 3, count_if_prime, 2,
      [{clause, 3, [{var, 3, 'X'}, {var, 3, 'Acc'}], [],
        [{'case', 3, {call, 3, {atom, 3, is_prime}, [{var, 3, 'X'}]},
          [{clause, 3, [{atom, 3, true}], [],
            [{op, 3, '+', {var, 3, 'Acc'}, {integer, 3, 1}}]},
           {clause, 3, [{var, 3, '_'}], [],
            [{var, 3, 'Acc'}]}]}]}]},
     %% is_prime(X) when X < 2 -> false;
     %% is_prime(2) -> true;
     %% is_prime(X) -> is_prime(X, 2).
     {function, 4, is_prime, 1,
      [{clause, 4, [{var, 4, 'X'}],
        [[{op, 4, '<', {var, 4, 'X'}, {integer, 4, 2}}]],
        [{atom, 4, false}]},
       {clause, 4, [{integer, 4, 2}], [],
        [{atom, 4, true}]},
       {clause, 4, [{var, 4, 'X'}], [],
        [{call, 4, {atom, 4, is_prime},
          [{var, 4, 'X'}, {integer, 4, 2}]}]}]},
     %% is_prime(X, D) when D*D > X -> true;
     %% is_prime(X, D) when X rem D =:= 0 -> false;
     %% is_prime(X, D) -> is_prime(X, D + 1).
     {function, 5, is_prime, 2,
      [{clause, 5, [{var, 5, 'X'}, {var, 5, 'D'}],
        [[{op, 5, '>',
           {op, 5, '*', {var, 5, 'D'}, {var, 5, 'D'}},
           {var, 5, 'X'}}]],
        [{atom, 5, true}]},
       {clause, 5, [{var, 5, 'X'}, {var, 5, 'D'}],
        [[{op, 5, '=:=',
           {op, 5, 'rem', {var, 5, 'X'}, {var, 5, 'D'}},
           {integer, 5, 0}}]],
        [{atom, 5, false}]},
       {clause, 5, [{var, 5, 'X'}, {var, 5, 'D'}], [],
        [{call, 5, {atom, 5, is_prime},
          [{var, 5, 'X'},
           {op, 5, '+', {var, 5, 'D'}, {integer, 5, 1}}]}]}]},
     {eof, 6}
    ].

%% exception_worker_forms/0 -- builds a module that produces
%% `exception_from` trace events.
%%
%% The module exports run/0, which calls throw_it/0 inside a
%% try/catch, then calls error_it/0 inside another try/catch.
%% Each call to a function that raises causes OTP to emit an
%% `exception_from` trace event for that function.
%%
%% Regenerate the fixture with:
%%   cargo xtask gen-fprof-fixtures
%%   cargo xtask gen-fprof-oracle
exception_worker_forms() ->
    [
     {attribute, 1, module, fprof_exception_worker},
     {attribute, 1, export, [{run, 0}]},
     %% run/0 ->
     %%   try throw_it() catch throw:_ -> ok end,
     %%   try error_it() catch error:_ -> ok end,
     %%   ok.
     {function, 2, run, 0,
      [{clause, 2, [], [],
        [{'try', 2,
          [{call, 2, {atom, 2, throw_it}, []}],
          [],
          [{clause, 2,
            [{tuple, 2, [{atom, 2, throw}, {var, 2, '_'},
                         {var, 2, '_'}]}],
            [],
            [{atom, 2, ok}]}],
          []},
         {'try', 2,
          [{call, 2, {atom, 2, error_it}, []}],
          [],
          [{clause, 2,
            [{tuple, 2, [{atom, 2, error}, {var, 2, '_'},
                         {var, 2, '_'}]}],
            [],
            [{atom, 2, ok}]}],
          []},
         {atom, 2, ok}]}]},
     %% throw_it() -> throw(my_throw).
     {function, 3, throw_it, 0,
      [{clause, 3, [], [],
        [{call, 3, {atom, 3, throw}, [{atom, 3, my_throw}]}]}]},
     %% error_it() -> error(my_error).
     {function, 4, error_it, 0,
      [{clause, 4, [], [],
        [{call, 4, {atom, 4, error}, [{atom, 4, my_error}]}]}]},
     {eof, 5}
    ].

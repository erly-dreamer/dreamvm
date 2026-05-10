#!/usr/bin/env escript
%%! -noshell
%%
%% gen_cprof_fixtures.erl -- generate cprof fixture ETF files
%%
%% Invoked as: escript <script> <scenario> <dest_dir>
%%
%% Writes term_to_binary(cprof:analyse(0)) to <dest_dir>/cprof.etf.

main([Scenario, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    %% Build a stable worker module so MFA strings are reproducible
    %% across regenerations. compile:forms gives us a module without
    %% escript-synthetic name noise.
    ensure_worker(),
    run(list_to_atom(Scenario), DestDir),
    ok.

ensure_worker() ->
    case code:is_loaded(cprof_worker) of
        false ->
            Forms = worker_forms(),
            {ok, cprof_worker, Bin, _Warnings} = compile:forms(Forms, [return]),
            {module, cprof_worker} = code:load_binary(cprof_worker, "cprof_worker.erl", Bin),
            ok;
        _ -> ok
    end.

worker_forms() ->
    %% sum_to(N) -> lists:foldl(fun cprof_worker:add/2, 0, lists:seq(1, N)).
    %% add(X, A) -> X + A.
    %% Hand-written abstract format so the generator does not depend
    %% on an external source file.
    [
     {attribute, 1, module, cprof_worker},
     {attribute, 1, export, [{sum_to, 1}, {add, 2}]},
     {function, 2, sum_to, 1,
      [{clause, 2, [{var, 2, 'N'}], [],
        [{call, 2,
          {remote, 2, {atom, 2, lists}, {atom, 2, foldl}},
          [{'fun', 2, {function, {atom, 2, cprof_worker},
                                 {atom, 2, add},
                                 {integer, 2, 2}}},
           {integer, 2, 0},
           {call, 2,
            {remote, 2, {atom, 2, lists}, {atom, 2, seq}},
            [{integer, 2, 1}, {var, 2, 'N'}]}]}]}]},
     {function, 3, add, 2,
      [{clause, 3, [{var, 3, 'X'}, {var, 3, 'A'}], [],
        [{op, 3, '+', {var, 3, 'X'}, {var, 3, 'A'}}]}]},
     {eof, 4}
    ].

%% ---- typical-analyse-1: sum_to(10000), analyse(0), 2-tuple form ----
run('typical-analyse-1', DestDir) ->
    cprof:start({cprof_worker, '_', '_'}),
    cprof_worker:sum_to(10000),
    cprof:pause(),
    Result = cprof:analyse(0),
    cprof:stop(),
    write_etf(DestDir, Result);

%% ---- single-module: same workload, analyse(cprof_worker, 0), 3-tuple form ----
run('single-module', DestDir) ->
    cprof:start({cprof_worker, '_', '_'}),
    cprof_worker:sum_to(10000),
    cprof:pause(),
    Result = cprof:analyse(cprof_worker, 0),
    cprof:stop(),
    write_etf(DestDir, Result);

%% ---- empty: start with non-matching pattern, analyse(0) -> {0, []} ----
%%
%% cprof:start/3 with a non-matching pattern sets zero breakpoints.
%% analyse(0) over all loaded modules finds nothing traced -> {0, []}.
run(empty, DestDir) ->
    cprof:start({nonexistent_module_xyz_rizer, '_', '_'}),
    cprof:pause(),
    Result = cprof:analyse(0),
    cprof:stop(),
    write_etf(DestDir, Result).

write_etf(DestDir, Term) ->
    Path = filename:join(DestDir, "cprof.etf"),
    Bin = term_to_binary(Term),
    ok = file:write_file(Path, Bin).

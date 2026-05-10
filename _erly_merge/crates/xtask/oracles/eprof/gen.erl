#!/usr/bin/env escript
%%! -noshell
%%
%% gen_eprof_fixtures.erl -- generate eprof fixture log + oracle.term
%%
%% Invoked as: escript <script> <scenario> <dest_dir>
%%
%% bpd record shape (eprof.erl):
%%   {bpd, N, Us, P, Mfa}
%%   P   = gb_tree: Pid -> [{Mfa, {Count, Us}}]
%%   Mfa = [{Mfa, {Count, Us}}]  (total aggregate list)
%%
%% oracle.term shape:
%%   {Mode, [{PidString, TotalCalls, TotalUs, TopMfas}]}
%%   TopMfas = [{MfaString, Calls, Us}] -- top 20, lex-sorted by MFA string

main([Scenario, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    %% Build a stable worker module so MFAs in the eprof output are
    %% reproducible across regenerations. Without this, escript wraps
    %% inline lambdas in a synthetic module whose name embeds timestamps.
    ensure_worker(),
    run(list_to_atom(Scenario), DestDir),
    ok.

ensure_worker() ->
    case code:is_loaded(eprof_worker) of
        false ->
            Forms = worker_forms(),
            {ok, eprof_worker, Bin, _Warnings} = compile:forms(Forms, [return]),
            {module, eprof_worker} = code:load_binary(eprof_worker, "eprof_worker.erl", Bin),
            ok;
        _ -> ok
    end.

worker_forms() ->
    %% sum_to(N) -> lists:foldl(fun eprof_worker:add/2, 0, lists:seq(1, N)).
    %% add(X, A) -> X + A.
    %% Hand-written abstract format so the generator does not depend
    %% on an external source file.
    [
     {attribute, 1, module, eprof_worker},
     {attribute, 1, export, [{sum_to, 1}, {add, 2}]},
     {function, 2, sum_to, 1,
      [{clause, 2, [{var, 2, 'N'}], [],
        [{call, 2,
          {remote, 2, {atom, 2, lists}, {atom, 2, foldl}},
          [{'fun', 2, {function, {atom, 2, eprof_worker},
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

%% ---- procs_typical: lists:foldl over lists:seq(1,10000), analyze procs ----
run(procs_typical, DestDir) ->
    LogFile = filename:join(DestDir, "eprof.log"),
    eprof:start(),
    eprof:log(LogFile),
    eprof:start_profiling([self()]),
    eprof_worker:sum_to(10000),
    eprof:stop_profiling(),
    eprof:analyze(procs, []),
    Bpd = eprof:dump_data(),
    eprof:stop(),
    write_oracle(DestDir, procs, Bpd);

%% ---- total_typical: same workload, analyze total ----
run(total_typical, DestDir) ->
    LogFile = filename:join(DestDir, "eprof.log"),
    eprof:start(),
    eprof:log(LogFile),
    eprof:start_profiling([self()]),
    eprof_worker:sum_to(10000),
    eprof:stop_profiling(),
    eprof:analyze(total, []),
    Bpd = eprof:dump_data(),
    eprof:stop(),
    write_oracle(DestDir, total, Bpd);

%% ---- multi_process: two child processes each do small work ----
%%
%% Coordination: parent spawns children with start as a sync signal,
%% then calls start_profiling before signalling them to start, and
%% waits for both to finish. This ensures both pids are captured.
%% Children call into the stable eprof_worker module so MFAs in the
%% output are reproducible (no escript-synthetic module names).
run(multi_process, DestDir) ->
    LogFile = filename:join(DestDir, "eprof.log"),
    eprof:start(),
    eprof:log(LogFile),
    Self = self(),
    Child1 = spawn(fun() ->
        receive start -> ok end,
        eprof_worker:sum_to(5000),
        Self ! {done, self()}
    end),
    Child2 = spawn(fun() ->
        receive start -> ok end,
        eprof_worker:sum_to(2500),
        Self ! {done, self()}
    end),
    eprof:start_profiling([Child1, Child2]),
    Child1 ! start,
    Child2 ! start,
    receive {done, Child1} -> ok end,
    receive {done, Child2} -> ok end,
    eprof:stop_profiling(),
    eprof:analyze(procs, []),
    Bpd = eprof:dump_data(),
    eprof:stop(),
    write_oracle(DestDir, procs, Bpd);

%% ---- empty: nothing_to_analyze (no profiling done) ----
run(empty, DestDir) ->
    LogFile = filename:join(DestDir, "eprof.log"),
    eprof:start(),
    eprof:log(LogFile),
    nothing_to_analyze = eprof:analyze(procs, []),
    eprof:stop(),
    %% Empty file: oracle has no processes.
    write_oracle_term(DestDir, {procs, []});

%% ---- filtered_empty: filter removes all rows ----
%%
%% The filter hides ALL data rows from the text output; the bpd still
%% holds the underlying data. The oracle must reflect what the TEXT
%% file contains (zero rows), not the raw bpd. We record the per-
%% process total from the bpd but with an empty MFA list, matching
%% what the Rust parser will see (a block with two adjacent separator
%% lines and no data rows between them).
run(filtered_empty, DestDir) ->
    LogFile = filename:join(DestDir, "eprof.log"),
    eprof:start(),
    eprof:log(LogFile),
    eprof:start_profiling([self()]),
    eprof_worker:sum_to(100),
    eprof:stop_profiling(),
    %% Filter requires calls >= 1000000 -- removes all rows.
    eprof:analyze(procs, [{filter, [{calls, 1000000}]}]),
    {bpd, _N, _Us, P, _MfaList} = eprof:dump_data(),
    eprof:stop(),
    %% Build oracle with empty MFA lists per process (filter removed them all).
    PidList = gb_trees:to_list(P),
    Procs = lists:filtermap(fun({Pid, MfaList}) ->
        Pairs = [{C, U} || {_MFA, {C, U}} <- MfaList, C > 0 orelse U > 0],
        {TotalCalls, TotalUs} = lists:foldl(fun({C, U}, {AC, AU}) ->
            {AC + C, AU + U}
        end, {0, 0}, Pairs),
        case TotalCalls =:= 0 andalso TotalUs =:= 0 of
            true  -> false;
            false ->
                PidStr = pid_to_string(Pid),
                {true, {PidStr, TotalCalls, TotalUs, []}}
        end
    end, PidList),
    write_oracle_term(DestDir, {procs, Procs}).

%% ---------------------------------------------------------------------------
%% Oracle writing
%% ---------------------------------------------------------------------------

write_oracle(DestDir, Mode, Bpd) ->
    Processes = bpd_to_oracle_processes(Mode, Bpd),
    write_oracle_term(DestDir, {Mode, Processes}).

write_oracle_term(DestDir, Term) ->
    OraclePath = filename:join(DestDir, "oracle.term"),
    Str = io_lib:format("~w", [Term]),
    ok = file:write_file(OraclePath, unicode:characters_to_binary(Str)).

%% bpd record: {bpd, N, Us, P, Mfa}
%%   P   = gb_tree mapping Pid -> [{Mfa, {Count, Us}}]
%%   Mfa = [{Mfa, {Count, Us}}]  (total aggregate)

bpd_to_oracle_processes(total, {bpd, _N, _Us, _P, MfaList}) ->
    %% Total mode uses the aggregate MFA list directly.
    Pairs = [{mfa_to_string(MFA), C, U}
             || {MFA, {C, U}} <- MfaList, C > 0 orelse U > 0],
    {TotalCalls, TotalUs} = sum_mfas(Pairs),
    TopMfas = top_mfas(Pairs, 20),
    [{"total", TotalCalls, TotalUs, TopMfas}];
bpd_to_oracle_processes(procs, {bpd, _N, _Us, P, _MfaList}) ->
    %% Procs mode: one entry per process in the pid tree.
    PidList = gb_trees:to_list(P),
    lists:filtermap(fun({Pid, MfaList}) ->
        Pairs = [{mfa_to_string(MFA), C, U}
                 || {MFA, {C, U}} <- MfaList, C > 0 orelse U > 0],
        {TotalCalls, TotalUs} = sum_mfas(Pairs),
        case TotalCalls =:= 0 andalso TotalUs =:= 0 of
            true  -> false;
            false ->
                TopMfas = top_mfas(Pairs, 20),
                PidStr = pid_to_string(Pid),
                {true, {PidStr, TotalCalls, TotalUs, TopMfas}}
        end
    end, PidList).

sum_mfas(Pairs) ->
    lists:foldl(fun({_MfaStr, C, U}, {AC, AU}) ->
        {AC + C, AU + U}
    end, {0, 0}, Pairs).

top_mfas(Pairs, N) ->
    %% Sort by (-calls, lex-mfa), take top N, then re-sort lex by MFA string.
    Sorted = lists:sort(fun({K1, V1, _}, {K2, V2, _}) ->
        if V1 > V2 -> true;
           V1 < V2 -> false;
           true -> K1 =< K2
        end
    end, Pairs),
    Top = lists:sublist(Sorted, N),
    lists:sort(fun({K1, _, _}, {K2, _, _}) -> K1 =< K2 end, Top).

mfa_to_string({M, F, A}) ->
    lists:flatten(io_lib:format("~w:~tw/~w", [M, F, A])).

pid_to_string(Pid) ->
    lists:flatten(io_lib:format("~w", [Pid])).

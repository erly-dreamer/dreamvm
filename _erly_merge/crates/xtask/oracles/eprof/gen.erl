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

%% ---- unicode_module: module with Cyrillic atom name (\x{HEX} in eprof log) ----
%%
%% eprof's format string is `~w:~tw/~w` (eprof.erl:779). The module slot
%% uses `~w` which routes through io_lib's `unicode_as_latin1` emitter
%% (io_lib.erl:1175-1178): codepoints > $\377 (255) are written as
%% `\x{HEX}`. So a module atom whose name contains codepoints >= 256
%% appears in the eprof log as `'\x{43F}\x{440}...'`, not as raw UTF-8.
%%
%% erl_lint rejects non-latin1 module names, so the module is built via
%% Core Erlang (bypassing erl_lint) and loaded with code:load_binary/3.
%% This is the only standard OTP mechanism for creating a loadable module
%% with a non-latin1 atom name.
%%
%% The Cyrillic word chosen is "\x{43F}\x{440}\x{438}\x{432}\x{435}\x{442}"
%% (приvet, "hello" in Russian). All six codepoints are > 255, so every
%% character in the module atom triggers the `\x{HEX}` emitter path.
run(unicode_module, DestDir) ->
    LogFile = filename:join(DestDir, "eprof.log"),
    %% Build and load the Unicode-named module via Core Erlang.
    UMod = list_to_atom([16#043F, 16#0440, 16#0438, 16#0432, 16#0435, 16#0442]),
    ensure_unicode_worker(UMod),
    eprof:start(),
    eprof:log(LogFile),
    eprof:start_profiling([self()]),
    UMod:greet(),
    eprof:stop_profiling(),
    eprof:analyze(procs, []),
    Bpd = eprof:dump_data(),
    eprof:stop(),
    write_oracle(DestDir, procs, Bpd);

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

%% ---------------------------------------------------------------------------
%% Unicode worker: module with a non-latin1 atom name.
%%
%% The module exports greet/0, module_info/0, and module_info/1.
%% module_info is required because eprof calls UMod:module_info(functions)
%% during stop_profiling to enumerate profiled MFAs.
%%
%% erl_lint rejects non-latin1 module names, so the module is constructed
%% via Core Erlang (bypassing erl_lint) and loaded with code:load_binary/3.
%% `compile:forms/2` with `[from_core]` accepts Core Erlang directly.
ensure_unicode_worker(UMod) ->
    case code:is_loaded(UMod) of
        false ->
            M = cerl:c_atom(UMod),
            %% greet/0 -> 42
            GrFun = cerl:c_fun([], cerl:c_int(42)),
            %% module_info/0 -> erlang:get_module_info(UMod)
            ModInfo0Fun = cerl:c_fun([],
                cerl:c_call(cerl:c_atom(erlang), cerl:c_atom(get_module_info),
                            [cerl:c_atom(UMod)])),
            %% module_info/1 Key -> erlang:get_module_info(UMod, Key)
            KeyVar = cerl:c_var('Key'),
            ModInfo1Fun = cerl:c_fun([KeyVar],
                cerl:c_call(cerl:c_atom(erlang), cerl:c_atom(get_module_info),
                            [cerl:c_atom(UMod), KeyVar])),
            Defs = [
                {cerl:c_var({greet, 0}),       GrFun},
                {cerl:c_var({module_info, 0}), ModInfo0Fun},
                {cerl:c_var({module_info, 1}), ModInfo1Fun}
            ],
            Exps = [
                cerl:c_var({greet, 0}),
                cerl:c_var({module_info, 0}),
                cerl:c_var({module_info, 1})
            ],
            CoreMod = cerl:c_module(M, Exps, [], Defs),
            {ok, UMod, Bin, _Warnings} = compile:forms(CoreMod, [from_core, return]),
            {module, UMod} = code:load_binary(UMod, "privet.beam", Bin),
            ok;
        _ -> ok
    end.

mfa_to_string({M, F, A}) ->
    %% Use ~tw for both module and function so that Unicode codepoints are
    %% emitted as raw characters (single-quoted when needed), matching
    %% what rizer's push_atom_name produces. This ensures the oracle MFA
    %% strings round-trip through the Rust parser's mfa.to_string() without
    %% the \x{HEX}-vs-raw-Unicode mismatch that ~w would introduce for
    %% module atoms with codepoints > 255.
    lists:flatten(io_lib:format("~tw:~tw/~w", [M, F, A])).

pid_to_string(Pid) ->
    lists:flatten(io_lib:format("~w", [Pid])).

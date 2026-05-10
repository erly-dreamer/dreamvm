#!/usr/bin/env escript
%%! -noshell
%%
%% gen_msacc_fixtures.erl -- generate msacc fixture ETF files.
%%
%% Invoked as: escript <script> <scenario> <dest_dir>
%%
%% Writes term_to_binary(...) bytes to <dest_dir>/msacc.etf.

main([Scenario, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    %% Enable msacc and run a deterministic workload that exercises
    %% multiple states across schedulers.
    erlang:system_flag(microstate_accounting, true),
    erlang:system_flag(microstate_accounting, reset),
    workload(),
    %% Disable so the snapshot does not keep moving while we read.
    erlang:system_flag(microstate_accounting, false),
    %% msacc:stats/0 returns the canonical wrapped msacc_data form
    %% (each thread map carries `'$type' => msacc_data`); this is
    %% what the type spec at lib/runtime_tools/src/msacc.erl lines
    %% 100-102 documents and what `from_file/1` expects to round-
    %% trip. The raw `erlang:statistics(microstate_accounting)`
    %% BIF returns threads WITHOUT the `$type` wrapper; that lower-
    %% level form is intentionally not the crate's input shape.
    Term = case list_to_atom(Scenario) of
        'typical-data' -> msacc:stats();
        'typical-stats' -> msacc:stats(realtime, msacc:stats())
    end,
    Path = filename:join(DestDir, "msacc.etf"),
    ok = file:write_file(Path, term_to_binary(Term)),
    ok.

workload() ->
    %% Spawn ~16 worker processes that each spin and sleep briefly.
    %% Aim is to put time into emulator/sleep/gc states. We use tiny
    %% `sleep(1)`s to avoid burning CI time -- counter VALUES are
    %% non-deterministic anyway and the oracle compares shape.
    Self = self(),
    Pids = [spawn(fun() -> worker(Self, N) end) || N <- lists:seq(1, 16)],
    [receive {done, P} -> ok end || P <- Pids],
    ok.

worker(Parent, _N) ->
    %% Each worker: a couple of GCs + brief sleep.
    L = [erlang:make_ref() || _ <- lists:seq(1, 100)],
    erlang:garbage_collect(),
    timer:sleep(1),
    erlang:garbage_collect(),
    _ = length(L),
    Parent ! {done, self()}.

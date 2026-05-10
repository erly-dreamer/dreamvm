#!/usr/bin/env escript
%%! -noshell
%%
%% gen_cover_fixtures.erl -- generate cover .coverdata fixtures
%%
%% Invoked as: escript <script> <scenario> <dest_dir>

main([Scenario, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    %% Use a separate tmpdir for worker .erl sources so only the
    %% cover.coverdata fixture lands in the committed fixture dir.
    {ok, TmpDir} = file_tmpdir("rizer_cover_gen"),
    try
        run(list_to_atom(Scenario), TmpDir, DestDir)
    after
        rm_rf(TmpDir)
    end,
    ok.

file_tmpdir(Prefix) ->
    Pid = os:getpid(),
    Name = lists:flatten(io_lib:format("~s_~s_~p", [Prefix, Pid, erlang:unique_integer([positive])])),
    Path = filename:join("/tmp", Name),
    %% ensure_dir creates parent dirs; we still need the leaf.
    ok = filelib:ensure_dir(Path ++ "/"),
    case file:make_dir(Path) of
        ok -> {ok, Path};
        {error, eexist} -> {ok, Path};
        Other -> Other
    end.

rm_rf(Path) ->
    case filelib:is_dir(Path) of
        true ->
            {ok, Files} = file:list_dir(Path),
            [rm_rf(filename:join(Path, F)) || F <- Files],
            file:del_dir(Path);
        false ->
            file:delete(Path)
    end.

%% ---- empty: cover started, no modules compiled ------------------
run(empty, _TmpDir, DestDir) ->
    {ok, _} = cover:start(),
    ok = cover:export(filename:join(DestDir, "cover.coverdata")),
    cover:stop();

%% ---- single-module: one worker, deterministic workload ----------
run('single-module', TmpDir, DestDir) ->
    Src = write_worker(TmpDir, worker_a, worker_a_src()),
    {ok, _} = cover:start(),
    {ok, worker_a} = cover:compile(Src, []),
    %% Workload: each call to run/1 enters once, calls double/1 twice
    %% per iteration. The exact counts come out in the bumps and
    %% become the oracle's load-bearing data.
    [worker_a:run(3) || _ <- lists:seq(1, 5)],
    ok = cover:export(filename:join(DestDir, "cover.coverdata")),
    cover:stop();

%% ---- multi-module: two workers ----------------------------------
run('multi-module', TmpDir, DestDir) ->
    SrcA = write_worker(TmpDir, worker_a, worker_a_src()),
    SrcB = write_worker(TmpDir, worker_b, worker_b_src()),
    {ok, _} = cover:start(),
    {ok, worker_a} = cover:compile(SrcA, []),
    {ok, worker_b} = cover:compile(SrcB, []),
    [worker_a:run(2) || _ <- lists:seq(1, 3)],
    [worker_b:greet(hello) || _ <- lists:seq(1, 4)],
    ok = cover:export(filename:join(DestDir, "cover.coverdata")),
    cover:stop().

%% ---- worker-source generators -----------------------------------

worker_a_src() ->
    <<"-module(worker_a).\n"
      "-export([run/1, double/1]).\n"
      "run(0) -> 0;\n"
      "run(N) when N > 0 ->\n"
      "    A = double(N),\n"
      "    B = double(A),\n"
      "    A + B + run(N - 1).\n"
      "double(X) -> X * 2.\n">>.

worker_b_src() ->
    <<"-module(worker_b).\n"
      "-export([greet/1]).\n"
      "greet(hello) -> say(\"hi\");\n"
      "greet(_) -> say(\"unknown\").\n"
      "say(S) -> length(S).\n">>.

write_worker(DestDir, Module, Src) ->
    Path = filename:join(DestDir, atom_to_list(Module) ++ ".erl"),
    ok = file:write_file(Path, Src),
    Path.

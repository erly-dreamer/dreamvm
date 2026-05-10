#!/usr/bin/env escript
%%! -noshell
main([Scenario, DestDir]) ->
    run(list_to_atom(Scenario), DestDir),
    ok.

run(single_node_typical, DestDir) ->
    %% TTB writes the session in cwd; cd into a temp staging dir,
    %% then move the produced session-dir contents into DestDir.
    Stage = filename:join(DestDir, "_stage"),
    ok = filelib:ensure_dir(filename:join(Stage, "x")),
    {ok, Cwd0} = file:get_cwd(),
    ok = file:set_cwd(Stage),
    {ok, _} = ttb:tracer(node(), [{file, "session"}]),
    {ok, _} = ttb:p(self(), [c, m, sos, sol, timestamp]),
    %% Generate a few traceable events.
    spawn(fun() ->
        lists:seq(1, 5),
        receive after 30 -> ok end
    end),
    timer:sleep(80),
    stopped = ttb:stop([]),
    {ok, Files} = file:list_dir("."),
    [SessionDir] = [F || F <- Files, lists:prefix("ttb_upload_", F)],
    SessionPath = filename:join(Stage, SessionDir),
    {ok, Inside} = file:list_dir(SessionPath),
    %% Move every file in the session dir up to DestDir.
    lists:foreach(
        fun(Name) ->
            Src = filename:join(SessionPath, Name),
            Dst = filename:join(DestDir, Name),
            {ok, _} = file:copy(Src, Dst)
        end, Inside),
    %% Also copy ttb_last_config since it sits at the cwd level
    %% (mnesia's parallel: a fixture-internal helper file).
    file:set_cwd(Cwd0),
    %% Clean up the staging dir.
    os:cmd("rm -rf " ++ Stage).

#!/usr/bin/env escript
%%! -noshell
main([Scenario, DestDir]) ->
    run(list_to_atom(Scenario), DestDir),
    ok.

run(halt_typical, DestDir) ->
    Path = filename:join(DestDir, "halt-typical.log"),
    delete_if_exists(Path),
    Name = halt_log,
    {ok, Name} = disk_log:open([
        {name, Name}, {file, Path},
        {type, halt}, {format, internal}
    ]),
    Entries = [
        {hello, world},
        42,
        [1, 2, 3, 4, 5],
        #{key => value, count => 7},
        {nested, {tuple, with, atoms}, []},
        <<"binary payload">>,
        true,
        {'$tagged', 1.5},
        large_atom,
        {ok, [a, b, c]}
    ],
    [ok = disk_log:log(Name, E) || E <- Entries],
    ok = disk_log:close(Name);

run(mnesia_dcl_typical, DestDir) ->
    %% A mnesia .DCL file is a standard internal-format halt-log.
    %% Synthesise the contents directly without a running mnesia
    %% so the fixture is deterministic.
    Path = filename:join(DestDir, "mnesia-dcl-typical.DCL"),
    delete_if_exists(Path),
    Name = dcl_log,
    {ok, Name} = disk_log:open([
        {name, Name}, {file, Path},
        {type, halt}, {format, internal}
    ]),
    %% Header term mirrors mnesia's #log_header{} record shape.
    Header = {log_header, dcl_log, "1.2", '4.20.4', node(), {1700,0,0}},
    ok = disk_log:log(Name, Header),
    Commits = [
        {{accounts, 1}, {1, "Alice", 100}, write},
        {{accounts, 2}, {2, "Bob",   200}, write},
        {{accounts, 1}, undefined,         delete},
        {{accounts, 3}, {3, "Carol", 300}, write}
    ],
    [ok = disk_log:log(Name, E) || E <- Commits],
    ok = disk_log:close(Name);

run(wrap_typical, DestDir) ->
    Base = filename:join(DestDir, "wrap-typical"),
    %% Clean any prior wrap-log files.
    [delete_if_exists(P)
     || P <- filelib:wildcard(Base ++ "*")],
    Name = wrap_log,
    %% 3 segments x 512 bytes each.
    {ok, Name} = disk_log:open([
        {name, Name}, {file, Base},
        {type, wrap}, {format, internal},
        {size, {512, 3}}
    ]),
    %% Log enough small entries to fill segment 1 and roll into 2.
    Entries = [{wrap_entry, N, lists:duplicate(20, $x)}
               || N <- lists:seq(1, 25)],
    [ok = disk_log:log(Name, E) || E <- Entries],
    ok = disk_log:close(Name).

delete_if_exists(Path) ->
    case file:delete(Path) of
        ok -> ok;
        {error, enoent} -> ok
    end.

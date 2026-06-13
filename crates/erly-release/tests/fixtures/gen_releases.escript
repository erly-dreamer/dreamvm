#!/usr/bin/env escript
%%! -pa .
main(_) ->
    %% Build #release{} records exactly as release_handler defines them:
    %% -record(release, {name, vsn, erts_vsn, libs = [], status}).
    %% On disk a record is the tagged tuple
    %% {release, Name, Vsn, ErtsVsn, Libs, Status}.
    Releases =
        [{release, "my_app", "1.0.0", "14.0",
          [{kernel, "9.0", "lib/kernel-9.0"},
           {stdlib, "5.0", "lib/stdlib-5.0"},
           {my_app, "1.0.0", "lib/my_app-1.0.0"}],
          permanent},
         {release, "my_app", "1.1.0", "14.0",
          [{kernel, "9.0", "lib/kernel-9.0"},
           {stdlib, "5.0", "lib/stdlib-5.0"},
           {my_app, "1.1.0", "lib/my_app-1.1.0"}],
          unpacked}],
    %% Write using the exact io:format spec release_handler:do_write_release/3 uses.
    {ok, Fd} = file:open("/tmp/RELEASES_fixture", [write, {encoding, utf8}]),
    ok = io:format(Fd, "%% ~s~n~tp.~n", [epp:encoding_to_string(utf8), Releases]),
    ok = file:close(Fd),
    %% Verify it round-trips through file:consult (what release_handler reads back).
    {ok, [Term]} = file:consult("/tmp/RELEASES_fixture"),
    io:format("consult_ok terms=~p~n", [length(Term)]),
    %% Also emit an empty RELEASES exactly as do_ensure_RELEASES does.
    ok = file:write_file("/tmp/RELEASES_empty", <<"[]. ">>),
    halt(0).

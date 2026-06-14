#!/usr/bin/env escript
%%! -noshell
%%
%% R3 relup fixture generator (committed + reproducible).
%%
%% Generates the committed R3 release-handling fixtures from the two-version
%% r3_relup_app: a `relup` (via systools:make_relup) and a `RELEASES` registry.
%% The .beam modules themselves are compiled by `cargo xtask gen-fixtures` from
%% sources/r3_relup_*.erl; this escript only produces the non-.beam release
%% artefacts.
%%
%% Run against the mise-pinned OTP 29.0.1:
%%
%%   cd crates/dreamvm-test-fixtures
%%   mise exec -- escript sources/r3_make_relup.escript
%%
%% which writes:
%%   fixtures/r3/relup       -- systools:make_relup output ("1" -> "2" upgrade)
%%   fixtures/r3/RELEASES     -- release_handler RELEASES registry (unpacked v2)
%%
%% The escript builds a throwaway release tree under a temp dir from the
%% committed .beam fixtures + generated .app/.appup/.rel resources, runs
%% systools:make_relup, and copies the resulting relup into fixtures/r3/.
%%
%% Determinism: make_relup output for a fixed appup + module set + OTP version
%% is stable. Re-running on the same OTP pin yields byte-identical relup output.

-mode(compile).

main(_) ->
    FixturesCrate = filename:dirname(filename:dirname(escript:script_name())),
    BeamDir = filename:join([FixturesCrate, "fixtures"]),
    OutDir = filename:join([FixturesCrate, "fixtures", "r3"]),
    ok = filelib:ensure_dir(filename:join(OutDir, "x")),

    {ok, Tmp} = make_tmpdir(),
    try
        Versions = build_release_tree(Tmp, BeamDir),
        Relup = make_relup(Tmp),
        ok = file:write_file(filename:join(OutDir, "relup"), Relup),
        ok = make_releases(OutDir, Versions),
        io:format("R3 fixtures written to ~s~n", [OutDir])
    after
        del_dir_r(Tmp)
    end.

%% Build a temp release tree:
%%   Tmp/lib/r3_relup_app-1/ebin/{*.beam, .app, .appup}
%%   Tmp/lib/r3_relup_app-2/ebin/{*.beam, .app, .appup}
%%   Tmp/r3_relup-1.rel, Tmp/r3_relup-2.rel
%% Returns {ErtsVsn, KernelVsn, StdlibVsn, SaslVsn} for RELEASES.
build_release_tree(Tmp, BeamDir) ->
    Erts = erlang:system_info(version),
    Kernel = app_vsn(kernel),
    Stdlib = app_vsn(stdlib),
    Sasl = app_vsn(sasl),

    %% v1 app: server (vsn "1"), sup, app callback.
    V1Ebin = filename:join([Tmp, "lib", "r3_relup_app-1", "ebin"]),
    ok = filelib:ensure_dir(filename:join(V1Ebin, "x")),
    copy(filename:join(BeamDir, "r3_relup_server.beam"),
         filename:join(V1Ebin, "r3_relup_server.beam")),
    copy(filename:join(BeamDir, "r3_relup_sup.beam"),
         filename:join(V1Ebin, "r3_relup_sup.beam")),
    copy(filename:join(BeamDir, "r3_relup_app.beam"),
         filename:join(V1Ebin, "r3_relup_app.beam")),
    write_app(V1Ebin, "1"),

    %% v2 app: server (vsn "2", from the _v2.beam), sup, app callback, + appup.
    V2Ebin = filename:join([Tmp, "lib", "r3_relup_app-2", "ebin"]),
    ok = filelib:ensure_dir(filename:join(V2Ebin, "x")),
    copy(filename:join(BeamDir, "r3_relup_server_v2.beam"),
         filename:join(V2Ebin, "r3_relup_server.beam")),
    copy(filename:join(BeamDir, "r3_relup_sup.beam"),
         filename:join(V2Ebin, "r3_relup_sup.beam")),
    copy(filename:join(BeamDir, "r3_relup_app.beam"),
         filename:join(V2Ebin, "r3_relup_app.beam")),
    write_app(V2Ebin, "2"),
    write_appup(V2Ebin),

    write_rel(Tmp, "1", Erts, Kernel, Stdlib, Sasl),
    write_rel(Tmp, "2", Erts, Kernel, Stdlib, Sasl),

    {Erts, Kernel, Stdlib, Sasl}.

make_relup(Tmp) ->
    OtpLib = filename:join([code:root_dir(), "lib"]),
    Paths = [filename:join([Tmp, "lib", "r3_relup_app-1", "ebin"]),
             filename:join([Tmp, "lib", "r3_relup_app-2", "ebin"]),
             filename:join([OtpLib, "*", "ebin"])],
    case systools:make_relup(filename:join(Tmp, "r3_relup-2"),
                             [filename:join(Tmp, "r3_relup-1")],
                             [filename:join(Tmp, "r3_relup-1")],
                             [{path, Paths}, {outdir, Tmp}, silent]) of
        {ok, _Relup, _Mod, _Warnings} ->
            {ok, Bytes} = file:read_file(filename:join(Tmp, "relup")),
            Bytes;
        Error ->
            io:format(standard_error, "make_relup failed: ~p~n", [Error]),
            halt(1)
    end.

%% Write a RELEASES registry recording the v1 release as `permanent` and the v2
%% release as `unpacked` -- the state release_handler:unpack_release/1 leaves
%% before install_release/1 promotes it to `current`. R4 exercises the byte
%% transitions; R3 just observes the registry shape via erly-release.
make_releases(OutDir, {Erts, Kernel, Stdlib, Sasl}) ->
    Libs1 = [{kernel, Kernel, lib_path(kernel, Kernel)},
             {stdlib, Stdlib, lib_path(stdlib, Stdlib)},
             {sasl, Sasl, lib_path(sasl, Sasl)},
             {r3_relup_app, "1", "$ROOT/lib/r3_relup_app-1"}],
    Libs2 = [{kernel, Kernel, lib_path(kernel, Kernel)},
             {stdlib, Stdlib, lib_path(stdlib, Stdlib)},
             {sasl, Sasl, lib_path(sasl, Sasl)},
             {r3_relup_app, "2", "$ROOT/lib/r3_relup_app-2"}],
    Releases =
        [{release, "r3_relup", "1", Erts, Libs1, permanent},
         {release, "r3_relup", "2", Erts, Libs2, unpacked}],
    %% Reproduce release_handler:do_write_release/3's exact on-disk format
    %% (release_handler.erl): a `%% coding: utf-8` header followed by the single
    %% list term `[Release1, Release2].` -- file:consult/1 (and erly-release's
    %% parse_releases) reads the list. NOT one bare term per line.
    Bin = iolist_to_binary(
            io_lib:format("%% ~s~n~tp.~n",
                          [epp:encoding_to_string(utf8), Releases])),
    file:write_file(filename:join(OutDir, "RELEASES"), Bin).

lib_path(App, Vsn) ->
    "$ROOT/lib/" ++ atom_to_list(App) ++ "-" ++ Vsn.

%% --- resource writers -----------------------------------------------------

write_app(Ebin, Vsn) ->
    App = {application, r3_relup_app,
           [{description, "R3 relup test app"},
            {vsn, Vsn},
            {modules, [r3_relup_app, r3_relup_sup, r3_relup_server]},
            {registered, [r3_relup_sup, r3_relup_server]},
            {applications, [kernel, stdlib]},
            {mod, {r3_relup_app, []}}]},
    file:write_file(filename:join(Ebin, "r3_relup_app.app"),
                    io_lib:format("~p.~n", [App])).

write_appup(Ebin) ->
    Instrs = [{update, r3_relup_server, {advanced, {extra, r3}}},
              {load_module, r3_relup_sup},
              {load_module, r3_relup_app}],
    Appup = {"2",
             [{"1", Instrs}],
             [{"1", Instrs}]},
    file:write_file(filename:join(Ebin, "r3_relup_app.appup"),
                    io_lib:format("~p.~n", [Appup])).

write_rel(Tmp, Vsn, Erts, Kernel, Stdlib, Sasl) ->
    Rel = {release,
           {"r3_relup", Vsn},
           {erts, Erts},
           [{kernel, Kernel},
            {stdlib, Stdlib},
            {sasl, Sasl},
            {r3_relup_app, Vsn}]},
    file:write_file(filename:join(Tmp, "r3_relup-" ++ Vsn ++ ".rel"),
                    io_lib:format("~p.~n", [Rel])).

%% --- helpers --------------------------------------------------------------

app_vsn(App) ->
    application:load(App),
    {ok, Vsn} = application:get_key(App, vsn),
    Vsn.

copy(Src, Dst) ->
    {ok, _} = file:copy(Src, Dst).

make_tmpdir() ->
    Base = filename:join(["/tmp", "r3-make-relup-" ++ os:getpid()]),
    ok = filelib:ensure_dir(filename:join(Base, "x")),
    {ok, Base}.

del_dir_r(Dir) ->
    case file:list_dir(Dir) of
        {ok, Entries} ->
            [del_dir_r(filename:join(Dir, E)) || E <- Entries],
            file:del_dir(Dir);
        {error, enotdir} ->
            file:delete(Dir);
        {error, _} ->
            file:delete(Dir)
    end.

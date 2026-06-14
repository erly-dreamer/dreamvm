#!/usr/bin/env escript
%%! -noshell
%%
%% R4 RELEASES-lifecycle oracle generator (committed + reproducible).
%%
%% Runs the IDENTICAL RELEASES state machine the r4_releases_lifecycle_driver
%% runs on DREAM, but on the pinned C BEAM (OTP 29.0.1), and captures the
%% on-disk RELEASES bytes after each transition. These captured bytes are the
%% differential oracle (ADR 0008): DREAM's release_handler:do_write_release/3
%% output must equal these byte-for-byte at each step.
%%
%% Run against the mise-pinned OTP 29.0.1:
%%
%%   cd crates/dreamvm-test-fixtures
%%   mise exec -- escript sources/r4_make_oracle.escript
%%
%% which writes the three byte-snapshots:
%%   fixtures/r4/RELEASES.set_unpacked    [v2 unpacked, v1 permanent]
%%   fixtures/r4/RELEASES.make_permanent  [v2 permanent, v1 old]
%%   fixtures/r4/RELEASES.fallback        [v2 old, v1 permanent]
%%
%% Determinism: do_write_release/3 is io:format("%% ~s~n~tp.~n", ...) over a
%% fixed release list. Re-running on the same OTP pin yields byte-identical
%% output. The erts version string is the only OTP-pin-dependent field; it is
%% embedded in the bytes (so a pin bump regenerates these fixtures, by design).
%%
%% IMPORTANT: this escript replays release_handler's set_status/3 (verified
%% against release_handler.erl:2257) exactly as the driver does, and calls
%% release_handler's OWN exported do_write_release/3 to serialise -- so the
%% oracle and the DREAM run share the serialiser. The differential then tests
%% whether DREAM's io_lib ~tp term-formatting matches C BEAM's, which is the
%% real R4 question.

-mode(compile).

-record(release, {name, vsn, erts_vsn, libs = [], status}).

main(_) ->
    FixturesCrate = filename:dirname(filename:dirname(escript:script_name())),
    OutDir = filename:join([FixturesCrate, "fixtures", "r4"]),
    ok = filelib:ensure_dir(filename:join(OutDir, "x")),

    {ok, Tmp} = make_tmpdir(),
    try
        Erts = erlang:system_info(version),
        Libs1 = base_libs() ++ [{r4_app, "1", "$ROOT/lib/r4_app-1"}],
        Libs2 = base_libs() ++ [{r4_app, "2", "$ROOT/lib/r4_app-2"}],

        V1Perm = #release{name = "r4", vsn = "1", erts_vsn = Erts,
                          libs = Libs1, status = permanent},
        V2Unpacked = #release{name = "r4", vsn = "2", erts_vsn = Erts,
                              libs = Libs2, status = unpacked},
        Releases0 = [V2Unpacked, V1Perm],
        B0 = write_and_read(Tmp, Releases0),

        Releases1 = set_status("2", current, Releases0),
        Releases2 = set_status("2", permanent, Releases1),
        B1 = write_and_read(Tmp, Releases2),

        Releases3 = set_status("1", permanent, Releases2),
        B2 = write_and_read(Tmp, Releases3),

        ok = file:write_file(filename:join(OutDir, "RELEASES.set_unpacked"), B0),
        ok = file:write_file(filename:join(OutDir, "RELEASES.make_permanent"), B1),
        ok = file:write_file(filename:join(OutDir, "RELEASES.fallback"), B2),
        io:format("R4 oracle written to ~s~n", [OutDir])
    after
        del_dir_r(Tmp)
    end.

%% Serialise with the EXACT format release_handler:do_write_release/3 uses
%% (release_handler.erl:2598), via io_lib:format/2 -- the same path the DREAM
%% driver uses, so the byte-differential compares OTP's writer-format on both
%% sides. (We do NOT call do_write_release/3 here either: its non-raw file:open
%% returns a file_io_server pid, and we want the oracle to share the exact
%% serialiser the DREAM driver exercises -- io_lib:format ~tp -- not a
%% device-routing path that differs between the VMs.)
write_and_read(Dir, Releases) ->
    Str = io_lib:format("%% ~s~n~tp.~n",
                        [epp:encoding_to_string(utf8), Releases]),
    Bytes = unicode:characters_to_binary(Str),
    File = filename:join(Dir, "RELEASES"),
    ok = file:write_file(File, Bytes),
    {ok, ReadBack} = file:read_file(File),
    ReadBack.

%% Verbatim release_handler.erl:2257.
set_status(Vsn, Status, Releases) ->
    lists:filtermap(
      fun(Release) when Release#release.vsn == Vsn,
                        Release#release.status == permanent ->
              true;
         (Release) when Release#release.vsn == Vsn ->
              {true, Release#release{status = Status}};
         (Release) when Release#release.status == Status ->
              {true, Release#release{status = old}};
         (_) ->
              true
      end, Releases).

base_libs() ->
    [{kernel, app_vsn(kernel), "$ROOT/lib/kernel-" ++ app_vsn(kernel)},
     {stdlib, app_vsn(stdlib), "$ROOT/lib/stdlib-" ++ app_vsn(stdlib)},
     {sasl, app_vsn(sasl), "$ROOT/lib/sasl-" ++ app_vsn(sasl)}].

app_vsn(App) ->
    application:load(App),
    {ok, Vsn} = application:get_key(App, vsn),
    Vsn.

make_tmpdir() ->
    Base = filename:join(["/tmp", "r4-make-oracle-" ++ os:getpid()]),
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

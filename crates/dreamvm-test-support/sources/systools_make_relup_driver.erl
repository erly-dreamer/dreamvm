%% systools:make_relup BUILD-side driver: generates a `relup` (the upgrade +
%% downgrade instruction lists) from two `.rel` files + the apps' `.appup`
%% files via `systools:make_relup/4` on DREAM's interpreter, exactly as
%% `rebar3 relup` / `relx` do on C BEAM, and returns the generated relup term so
%% the Rust harness can differential it against C BEAM running the identical
%% call.
%%
%% `systools:make_relup/3,4` (lib/sasl/src/systools.erl ->
%% systools_relup:make_relup/4) reads the two `.rel` files, resolves each
%% application's `.app` + `.appup` from the code path, and -- for every app
%% whose version changed between the releases -- expands that app's `.appup`
%% upgrade/downgrade instruction list (a high-level list like
%% `[{load_module, M}]`) into the low-level relup instruction list
%% (`load_object_code` / `point_of_no_return` / `load` / `code_change` / ...)
%% via `systools_rc:translate_scripts/4`. The result is:
%%
%%   {"ToVsn", [{FromVsn, Descr, UpScript}], [{FromVsn, Descr, DownScript}]}
%%
%% This exercises: file:consult of the two `.rel`s + the `.appup`s, the `.app`
%% resolution walk over the code path, the appup-version matching (regexp/
%% exact), and `systools_rc`'s instruction expansion + sorting. A divergence in
%% any of those surfaces here.
%%
%% run(ToRelStem, FromRelStem, PathDirs):
%%   ToRelStem   -- the "to" `.rel` path WITHOUT ".rel".
%%   FromRelStem -- the "from" `.rel` path WITHOUT ".rel" (used as both the
%%                  upgrade-from and the downgrade-to base).
%%   PathDirs    -- a list of ebin dirs (charlists) added to the search path so
%%                  make_relup resolves the relapp `.app`/`.appup`/`.beam`.
%% `silent` returns the relup tuple as the 2nd element directly (no file read
%% needed; cf. lib/sasl/src/systools.erl make_relup/4 silent branch). Returns
%% {ok, RelupBin, Relup, Warnings} where RelupBin = term_to_binary(Relup). The
%% harness compares RelupBin against the C BEAM oracle byte-for-byte.
-module(systools_make_relup_driver).
-export([run/3]).

run(ToRelStem, FromRelStem, PathDirs) ->
    OutDir = filename:dirname(ToRelStem),
    {ok, Relup, systools_relup, Warnings} =
        systools:make_relup(ToRelStem, [FromRelStem], [FromRelStem],
                            [{path, PathDirs}, {outdir, OutDir}, silent]),
    {ok, term_to_binary(Relup), Relup, Warnings}.

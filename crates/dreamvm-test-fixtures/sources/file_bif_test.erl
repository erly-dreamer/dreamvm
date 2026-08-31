%% v0.5 Phase 1 (task #70) driver: exercise the prim_file:* +
%% erl_prim_loader:read_file/1 BIFs from interpreted Erlang and prove the
%% reply terms land at the BEAM-side caller in the right shape.
%%
%% The companion Rust test stages real fixtures under a tempdir, then calls
%% this module via Vm::run_scheduled. The DREAM-native intercepts in
%% dreamvm-bif-file do the actual std::fs work; this fixture is the
%% application_controller-shaped consumer, doing what `prim_consult`'s
%% read step does (the `case erl_prim_loader:read_file(F) of {ok, B} -> ...`
%% pattern in application_controller.erl).
%%
%% Each function returns:
%%   - `{ok, Binary}` / `{ok, [Charlist]}` / `{ok, #file_info{}}`
%%   - `{error, Posix}` (prim_file failure) or bare `error` (erl_prim_loader)
%% so the Rust side can pattern-match on the actual BEAM-level shape.
%%
%% OTP citations:
%%   prim_file:read_file/1      -- erts/preloaded/src/prim_file.erl:564
%%   erl_prim_loader:read_file  -- erts/preloaded/src/erl_prim_loader.erl:298
%%   application_controller     -- lib/kernel/src/application_controller.erl:1533
-module(file_bif_test).
-export([read/1, read_info/1, list/1, wrapper_list/1, server_list/1,
         wrapper_consult/1, server_consult/1, cwd/0, loader_read/1]).

read(Path) -> prim_file:read_file(Path).

read_info(Path) -> prim_file:read_file_info(Path).

list(Dir) -> prim_file:list_dir(Dir).

wrapper_list(Dir) -> file:list_dir(Dir).

%% Exercise the same registered-service request that file:list_dir/1 emits
%% after the selected interpreter stops bypassing file.beam.
server_list(Dir) -> gen_server:call(file_server_2, {list_dir, Dir}).

wrapper_consult(Path) -> file:consult(Path).

%% Drive the exact open -> io:read/get_until -> close transaction used by
%% file:consult/1. This stays separate from wrapper_consult/1 so the real-BEAM
%% evidence can exercise the FileHost terminal while the default interpreter
%% intentionally retains its direct compatibility intercept.
server_consult(Path) ->
    case file:open(Path, [read]) of
        {ok, Fd} ->
            _ = epp:set_encoding(Fd),
            Result = server_consult_stream(Fd, 1, []),
            _ = file:close(Fd),
            Result;
        Error ->
            Error
    end.

server_consult_stream(Fd, Line, Acc) ->
    case io:read(Fd, '', Line) of
        {ok, Term, EndLine} ->
            server_consult_stream(Fd, EndLine, [Term | Acc]);
        {error, Error} ->
            {error, Error};
        {error, Error, _Line} ->
            {error, Error};
        {eof, _Line} ->
            {ok, lists:reverse(Acc)}
    end.

cwd() -> prim_file:get_cwd().

loader_read(Path) -> erl_prim_loader:read_file(Path).

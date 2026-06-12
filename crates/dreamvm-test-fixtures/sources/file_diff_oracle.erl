%% ADR 0015 C4 -- the real-`.beam` differential for the `file_server_2` /
%% Chain-A file foundation.
%%
%% This fixture is driven from BOTH real OTP (the oracle) and DREAM, against the
%% SAME on-disk sandbox, and the returned term is asserted byte-for-byte equal
%% (ADR 0008 differential). It exercises the boot-path-critical `file:*` public
%% surface -- the shapes a real boot (`erl_prim_loader`, `code`, `filename`,
%% rebar3/dialyzer/dets/mnesia) leans on:
%%
%%   - file:read_file/1        -- whole-file binary read         {ok, Binary}
%%   - file:read_file_info/2   -- all three {time, T} modes      {ok, #file_info{}}
%%   - file:list_dir/1         -- directory entries (a set)      {ok, [Name]}
%%   - file:get_cwd/0          -- the cwd shape                  {ok, Charlist}
%%   - the error path          -- enoent vs badarg ORDERING      {error, Reason}
%%
%% The companion Rust test (`crates/dreamvm/tests/file_diff_oracle.rs`) stages
%% the sandbox, runs `run/1` under DREAM, runs the identical `.beam` under OTP
%% 29.0.1 `erl`, and compares.
%%
%% Determinism notes (why the projection, not the raw records):
%%   - `#file_info.atime` is read-time-dependent and OS-mount-dependent
%%     (`noatime`, `relatime`); the OTP and DREAM reads can land in different
%%     seconds. `#file_info.{inode,uid,gid,links,major_device,minor_device}` are
%%     filesystem identity, not term-conversion concerns. So the projection pins
%%     the conversion-load-bearing, deterministic fields: `size`, `type`,
%%     `access`, and -- the actual C4 guard -- the STRUCTURAL SHAPE the three
%%     `{time, T}` modes render mtime in (a `{{Y,Mo,D},{H,Mi,S}}` calendar tuple
%%     for `local`/`universal`, a bare integer for `posix`). That shape is
%%     exactly what crosses the `erly_etf::Term` <-> `dreamvm_term::Term`
%%     boundary the design names as the fidelity risk.
%%   - `list_dir/1` order is unspecified, so the test sorts both sides.
%%
%% OTP citations (no fabrication -- verified against the 29.0.1 source tree):
%%   file:read_file/1          lib/kernel/src/file.erl   (call/2 -> prim_file)
%%   file:read_file_info/2     lib/kernel/src/file.erl   ({time, local|universal|posix})
%%   file:list_dir/1           lib/kernel/src/file.erl
%%   file:get_cwd/0            lib/kernel/src/file.erl
%%   #file_info{}              lib/kernel/include/file.hrl (size,type,access,atime,
%%                                                          mtime,ctime,...)
%%   read_info time semantics  erts/preloaded/src/prim_file.erl (read_info_1)
-module(file_diff_oracle).
-export([run/1]).

-include_lib("kernel/include/file.hrl").

%% `Sandbox` is a directory holding:
%%   hello.txt  -- the 10-byte content <<"BEAM lives">>
%%   sub/       -- an empty subdirectory (so list_dir has a stable entry set)
%% The Rust harness stages it identically before invoking DREAM and OTP.
run(Sandbox) ->
    File = filename:join(Sandbox, "hello.txt"),
    [
        {read_file, file:read_file(File)},
        {read_file_info_local, info_projection(File, local)},
        {read_file_info_universal, info_projection(File, universal)},
        {read_file_info_posix, info_projection(File, posix)},
        {list_dir, list_dir_sorted(Sandbox)},
        {get_cwd, cwd_shape()},
        {enoent, file:read_file(filename:join(Sandbox, "does_not_exist"))},
        {badarg, read_badarg()}
    ].

%% Project the deterministic, conversion-critical fields of #file_info{} plus the
%% STRUCTURAL SHAPE of the mtime field under the requested time mode.
info_projection(File, TimeMode) ->
    case file:read_file_info(File, [{time, TimeMode}]) of
        {ok, FI} ->
            {ok, {
                {size, FI#file_info.size},
                {type, FI#file_info.type},
                {access, FI#file_info.access},
                {mtime_shape, time_shape(FI#file_info.mtime)}
            }};
        {error, R} ->
            {error, R}
    end.

%% The shape a rendered time field takes -- the C4 fidelity guard. `local` and
%% `universal` render a calendar `{{Y,Mo,D},{H,Mi,S}}` tuple; `posix` renders a
%% bare integer (seconds since the epoch).
time_shape({{Y, Mo, D}, {H, Mi, S}})
  when is_integer(Y), is_integer(Mo), is_integer(D),
       is_integer(H), is_integer(Mi), is_integer(S) ->
    datetime_tuple;
time_shape(N) when is_integer(N) ->
    posix_integer;
time_shape(Other) ->
    {unexpected, Other}.

list_dir_sorted(Dir) ->
    case file:list_dir(Dir) of
        {ok, Names} -> {ok, lists:sort(Names)};
        {error, R} -> {error, R}
    end.

%% get_cwd returns {ok, Charlist}; the absolute path differs per machine, so pin
%% only the SHAPE: an `ok`-tagged non-empty charlist (proper list of integers).
cwd_shape() ->
    case file:get_cwd() of
        {ok, Cwd} when is_list(Cwd), Cwd =/= [] ->
            case lists:all(fun(C) -> is_integer(C) andalso C >= 0 end, Cwd) of
                true -> {ok, charlist};
                false -> {ok, {not_a_charlist, Cwd}}
            end;
        Other ->
            Other
    end.

%% read_file/1 on a non-name argument: OTP raises `badarg` (a name must be a
%% string/binary/iolist). This pins the badarg-vs-enoent distinction: a bad
%% ARGUMENT TYPE is badarg (caught here), a well-typed-but-absent path is enoent
%% (the `enoent` clause above).
read_badarg() ->
    try file:read_file({bad, name, arg}) of
        Result -> {no_raise, Result}
    catch
        error:badarg -> badarg_raised;
        Class:Reason -> {unexpected_exception, Class, Reason}
    end.

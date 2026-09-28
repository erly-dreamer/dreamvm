%% ADR 0015 C4 -- the real-`.beam` differential for the `file_server_2` /
%% Chain-A file foundation.
%%
%% This fixture is driven from BOTH real OTP (the oracle) and DREAM, against the
%% SAME on-disk sandbox, and the decoded external terms are asserted
%% structurally equal (ADR 0008 differential). It exercises the
%% boot-path-critical `file:*` public
%% surface -- the shapes a real boot (`erl_prim_loader`, `code`, `filename`,
%% rebar3/dialyzer/dets/mnesia) leans on:
%%
%%   - file:read_file/1        -- whole-file binary read         {ok, Binary}
%%   - file:read_file_info/2   -- all three {time, T} modes      {ok, #file_info{}}
%%   - file:list_dir/1         -- directory entries (a set)      {ok, [Name]}
%%   - file:get_cwd/0          -- the cwd shape                  {ok, Charlist}
%%   - the error path          -- enoent vs badarg ORDERING      {error, Reason}
%%   - write-side iodata       -- byte heads vs illegal integer tails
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
    AtomFile = list_to_atom(File),
    [
        {read_file, file:read_file(File)},
        {read_file_atom, file:read_file(AtomFile)},
        {prim_read_file_atom, prim_file:read_file(AtomFile)},
        {read_file_info_atom, info_size(file:read_file_info(AtomFile))},
        {prim_read_file_info_atom, prim_file:read_file_info(AtomFile)},
        {read_link_info_atom, info_size(file:read_link_info(AtomFile))},
        {prim_read_link_info_atom, prim_file:read_link_info(AtomFile)},
        {read_file_info2_atom,
         info_size(file:read_file_info(AtomFile, [{time, posix}]))},
        {prim_read_file_info2_atom,
         prim_file:read_file_info(AtomFile, [{time, posix}])},
        {read_link_info2_atom,
         info_size(file:read_link_info(AtomFile, [{time, posix}]))},
        {prim_read_link_info2_atom,
         prim_file:read_link_info(AtomFile, [{time, posix}])},
        {metadata_option_edges, metadata_option_edges(File, Sandbox)},
        {read_file_info_local, info_projection(File, local)},
        {read_file_info_universal, info_projection(File, universal)},
        {read_file_info_posix, info_projection(File, posix)},
        {read_handle_info_unlinked, unlinked_handle_info_projection(Sandbox)},
        {list_dir, list_dir_sorted(Sandbox)},
        {get_cwd, cwd_shape()},
        {enoent, file:read_file(filename:join(Sandbox, "does_not_exist"))},
        {badarg, read_badarg()},
        {write_iodata, write_iodata_shapes(Sandbox)},
        {write_validation_order, write_validation_order(Sandbox)}
    ].

info_size({ok, FI}) ->
    {ok, FI#file_info.size};
info_size(Other) ->
    Other.

metadata_option_edges(File, Sandbox) ->
    Missing = filename:join(Sandbox, "missing_metadata_option"),
    [
        {bare_time, metadata_option_result(read_file_info, File, [time])},
        {unknown_time_missing,
         metadata_option_result(read_file_info, Missing, [{time, unknown}])},
        {improper_options,
         metadata_option_result(read_file_info, File, [foo | bar])},
        {link_unknown_time,
         metadata_option_result(read_link_info, File, [{time, unknown}])},
        {link_unknown_time_missing,
         metadata_option_result(read_link_info, Missing, [{time, unknown}])},
        {first_time_wins,
         info_size(prim_file:read_file_info(File,
                                            [{time, posix}, {time, unknown}]))}
    ].

metadata_option_result(Function, File, Options) ->
    try apply(prim_file, Function, [File, Options]) of
        Result -> Result
    catch
        error:Reason -> {raised, Reason}
    end.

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

%% `prim_file:read_handle_info/2` is an fstat operation, not a second path
%% lookup. Keep the handle open while unlinking its directory entry and project
%% only stable semantic fields: content size, file type, and the Unix link
%% count. Inode numbers and timestamps intentionally stay outside the oracle.
unlinked_handle_info_projection(Sandbox) ->
    Path = filename:join(Sandbox, "open_unlinked_info"),
    _ = prim_file:delete(Path),
    ok = prim_file:write_file(Path, <<"open-unlinked">>),
    case prim_file:open(Path, [read, raw, binary]) of
        {ok, Fd} ->
            Result =
                case prim_file:delete(Path) of
                    ok ->
                        project_handle_info(Fd);
                    DeleteError ->
                        {unlink_failed, DeleteError}
                end,
            _ = prim_file:close(Fd),
            _ = prim_file:delete(Path),
            Result;
        OpenError ->
            _ = prim_file:delete(Path),
            {open_failed, OpenError}
    end.

project_handle_info(Fd) ->
    case prim_file:read_handle_info(Fd, [{time, posix}]) of
        {ok, FI} ->
            {ok, {
                {size, FI#file_info.size},
                {type, FI#file_info.type},
                {links, FI#file_info.links}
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

%% OTP's generic iolist traversal accepts byte integers only in list-head
%% positions. A byte at the root or in an improper integer tail is badarg,
%% including when the improper list is nested. A byte-aligned binary is a legal
%% improper tail. The successful cases read the file back to pin byte order as
%% well as acceptance.
write_iodata_shapes(Sandbox) ->
    Results = [
        {root_byte,
         file:write_file(filename:join(Sandbox, "root_byte"), 1)},
        {improper_integer_tail,
         file:write_file(filename:join(Sandbox, "integer_tail"), [1 | 2])},
        {nested_improper_integer_tail,
         file:write_file(filename:join(Sandbox, "nested_integer_tail"), [[1 | 2]])},
        {valid_byte_heads,
         write_and_read(filename:join(Sandbox, "byte_heads"), [0, 255])},
        {valid_improper_binary_tail,
         write_and_read(filename:join(Sandbox, "binary_tail"), [1 | <<2, 3>>])}
    ],
    %% The same on-disk sandbox is replayed under OTP and DREAM. Remove every
    %% probe path so the first run cannot change the second run's list_dir view.
    _ = [file:delete(filename:join(Sandbox, Name)) ||
            Name <- ["root_byte", "integer_tail", "nested_integer_tail",
                     "byte_heads", "binary_tail"]],
    Results.

write_and_read(File, IOData) ->
    case file:write_file(File, IOData) of
        ok -> file:read_file(File);
        Error -> Error
    end.

%% `file:write_file/{2,3}` validates iodata before opening, so malformed data
%% neither creates nor truncates a path and wins over a missing-parent error.
%% The lower `prim_file:write_file/2` helper opens first: missing-parent
%% `enoent` wins, and a writable target is created or truncated before its
%% write returns `{error,badarg}`. These side effects are part of OTP behavior,
%% not interchangeable implementation details.
write_validation_order(Sandbox) ->
    Missing = filename:join([Sandbox, "missing_parent", "out"]),
    Public2New = filename:join(Sandbox, "public2_new"),
    Public2Existing = filename:join(Sandbox, "public2_existing"),
    Public3New = filename:join(Sandbox, "public3_new"),
    Public3Existing = filename:join(Sandbox, "public3_existing"),
    Public3Exclusive = filename:join(Sandbox, "public3_append_exclusive"),
    Prim2New = filename:join(Sandbox, "prim2_new"),
    Prim2Existing = filename:join(Sandbox, "prim2_existing"),
    ProbePaths = [Public2New, Public2Existing, Public3New, Public3Existing,
                  Public3Exclusive, Prim2New, Prim2Existing],
    _ = [file:delete(Path) || Path <- ProbePaths],
    ok = file:write_file(Public2Existing, <<"keep-public-2">>),
    ok = file:write_file(Public3Existing, <<"keep-public-3">>),
    ok = file:write_file(Public3Exclusive, <<"keep-exclusive">>),
    ok = file:write_file(Prim2Existing, <<"truncate-me">>),
    Results = [
        {public2_missing_parent,
         file:write_file(Missing, [1 | 2])},
        {public2_new,
         file:write_file(Public2New, [1 | 2]),
         file:read_file(Public2New)},
        {public2_existing,
         file:write_file(Public2Existing, [1 | 2]),
         file:read_file(Public2Existing)},
        {public3_missing_parent,
         file:write_file(Missing, [1 | 2], [])},
        {public3_new,
         file:write_file(Public3New, [1 | 2], []),
         file:read_file(Public3New)},
        {public3_existing,
         file:write_file(Public3Existing, [1 | 2], []),
         file:read_file(Public3Existing)},
        {public3_append_exclusive,
         file:write_file(Public3Exclusive, <<"replace">>, [append, exclusive]),
         file:read_file(Public3Exclusive)},
        {public3_append_exclusive_invalid_iodata,
         file:write_file(Public3Exclusive, [1 | 2], [append, exclusive]),
         file:read_file(Public3Exclusive)},
        {prim2_missing_parent,
         prim_file:write_file(Missing, [1 | 2])},
        {prim2_new,
         prim_file:write_file(Prim2New, [1 | 2]),
         file:read_file(Prim2New)},
        {prim2_existing,
         prim_file:write_file(Prim2Existing, [1 | 2]),
         file:read_file(Prim2Existing)}
    ],
    _ = [file:delete(Path) || Path <- ProbePaths],
    Results.

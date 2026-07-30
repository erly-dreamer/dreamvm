#!/usr/bin/env escript
%%! -noshell
%% Pinned-OTP probe for erly-file reply shapes.

-mode(compile).
-include_lib("kernel/include/file.hrl").

main(_) ->
    Root = filename:join("/tmp", "erly_file_oracle_" ++ os:getpid()),
    ok = file:make_dir(Root),
    Source = filename:join(Root, "source.bin"),
    RenameSource = filename:join(Root, "rename-source.bin"),
    ok = file:write_file(Source, <<"oracle bytes">>),
    ok = file:write_file(RenameSource, <<"rename me">>),
    ok = file:change_mode(Source, 8#644),
    Lines = read_lines(),
    try
        lists:foreach(fun(Line) -> run_scenario(Root, Line) end, Lines)
    after
        _ = file:del_dir_r(Root)
    end,
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

run_scenario(_Root, "") ->
    ok;
run_scenario(Root, Line) ->
    [Desc, Scenario] = string:split(Line, "\t", all),
    Reply = canonicalize(Scenario, invoke(Root, Scenario)),
    io:format("~s\t~s~n", [Desc, bin2hex(term_to_binary(Reply))]).

%% File metadata includes host-specific identifiers and run-specific times.
%% Directory order is unspecified. Canonicalize those values only after OTP
%% has produced and shaped the real reply.
canonicalize("list_dir_present", {ok, Names}) ->
    {ok, lists:sort(Names)};
canonicalize("file_info_local", {ok, Info = #file_info{}}) ->
    Time = {{2020, 1, 2}, {3, 4, 5}},
    {ok, canonical_file_info(Info, Time)};
canonicalize("file_info_posix", {ok, Info = #file_info{}}) ->
    {ok, canonical_file_info(Info, 1577934245)};
canonicalize("file_info_raw", {ok, Info = #file_info{}}) ->
    {ok, canonical_file_info(Info, 1577934245)};
canonicalize("read_link_info", {ok, Info = #file_info{}}) ->
    {ok, canonical_file_info(Info, 1577934245)};
canonicalize(_Scenario, Reply) ->
    Reply.

canonical_file_info(Info, Time) ->
    Info#file_info{
        atime = Time,
        mtime = Time,
        ctime = Time,
        major_device = 1,
        minor_device = 2,
        inode = 3,
        uid = 4,
        gid = 5
    }.

invoke(Root, "read_file_present") ->
    file:read_file(filename:join(Root, "source.bin"));
invoke(Root, "read_file_absent") ->
    file:read_file(filename:join(Root, "absent.bin"));
invoke(Root, "list_dir_present") ->
    file:list_dir(Root);
invoke(Root, "list_dir_absent") ->
    file:list_dir(filename:join(Root, "absent"));
invoke(Root, "file_info_local") ->
    file:read_file_info(filename:join(Root, "source.bin"));
invoke(Root, "file_info_posix") ->
    file:read_file_info(filename:join(Root, "source.bin"), [{time, posix}]);
invoke(Root, "file_info_raw") ->
    file:read_file_info(filename:join(Root, "source.bin"), [raw, {time, posix}]);
invoke(Root, "file_info_absent") ->
    file:read_file_info(filename:join(Root, "absent.bin"));
invoke(Root, "write_file_ok") ->
    file:write_file(filename:join(Root, "written.bin"), <<"written">>);
invoke(Root, "write_file_append") ->
    file:write_file(filename:join(Root, "written.bin"), <<"+append">>, [append]);
invoke(Root, "write_file_exclusive") ->
    file:write_file(filename:join(Root, "written.bin"), <<"exclusive">>, [exclusive]);
invoke(Root, "make_dir_ok") ->
    file:make_dir(filename:join(Root, "subdir"));
invoke(Root, "make_dir_exists") ->
    file:make_dir(filename:join(Root, "subdir"));
invoke(Root, "rename_ok") ->
    file:rename(filename:join(Root, "rename-source.bin"),
                filename:join(Root, "renamed.bin"));
invoke(Root, "make_link_ok") ->
    file:make_link(filename:join(Root, "source.bin"),
                   filename:join(Root, "hard-link.bin"));
invoke(Root, "make_symlink_ok") ->
    file:make_symlink("source.bin", filename:join(Root, "symlink.bin"));
invoke(Root, "read_link_ok") ->
    file:read_link(filename:join(Root, "symlink.bin"));
invoke(Root, "read_link_not_link") ->
    file:read_link(filename:join(Root, "source.bin"));
invoke(Root, "read_link_info") ->
    file:read_link_info(filename:join(Root, "symlink.bin"), [{time, posix}]);
invoke(Root, "change_mode_ok") ->
    file:change_mode(filename:join(Root, "source.bin"), 8#640);
invoke(Root, "change_time_ok") ->
    file:change_time(filename:join(Root, "source.bin"),
                     {{2020, 1, 2}, {3, 4, 5}});
invoke(Root, "delete_ok") ->
    file:delete(filename:join(Root, "hard-link.bin"));
invoke(Root, "delete_absent") ->
    file:delete(filename:join(Root, "absent.bin"));
invoke(Root, "del_dir_nonempty") ->
    file:del_dir(Root);
invoke(_Root, Unknown) ->
    exit({unknown_scenario, Unknown}).

bin2hex(Bin) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= Bin >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.

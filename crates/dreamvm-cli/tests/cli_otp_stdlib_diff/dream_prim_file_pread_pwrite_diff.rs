//! Positioned raw-file semantics, including `allocate` and `advise` argument
//! errors, match the pinned OTP in both compositions.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir]) ->
    Path = filename:join(Dir, "positioned.bin"),
    ok = file:write_file(Path, <<"abcdef">>),
    {ok, Fd} = file:open(Path, [raw, binary, read, write]),

    emit(pread3, call(fun() -> prim_file:pread(Fd, 1, 3) end)),
    emit(pread2, call(fun() -> prim_file:pread(Fd, [{0, 0}, {99, 2}]) end)),
    emit(pwrite3, call(fun() -> prim_file:pwrite(Fd, 1, [<<"X">>, [89]]) end)),
    emit(pwrite2, call(fun() -> prim_file:pwrite(Fd, [{3, <<"Z">>}, {4, [49]}]) end)),
    emit(file_pread, call(fun() -> file:pread(Fd, 0, 6) end)),
    emit(file_pwrite, call(fun() -> file:pwrite(Fd, 5, <<"Q">>) end)),

    emit(pread_atom, call(fun() -> prim_file:pread(Fd, nope, 1) end)),
    emit(pread_float, call(fun() -> prim_file:pread(Fd, 1.0, 1) end)),
    emit(pread_negative, call(fun() -> prim_file:pread(Fd, -1, 1) end)),
    emit(pread_big, call(fun() -> prim_file:pread(Fd, 1 bsl 100, 1) end)),
    emit(pwrite_bad_iolist, call(fun() -> prim_file:pwrite(Fd, 0, [256]) end)),
    emit(pwrite_bad_offset, call(fun() -> prim_file:pwrite(Fd, nope, <<"x">>) end)),
    emit(pwrite_float, call(fun() -> prim_file:pwrite(Fd, 1.0, <<"x">>) end)),
    emit(pwrite_big, call(fun() -> prim_file:pwrite(Fd, 1 bsl 64, <<"x">>) end)),
    emit(allocate_atom, call(fun() -> file:allocate(Fd, nope, 1) end)),
    emit(allocate_float, call(fun() -> file:allocate(Fd, 1.0, 1) end)),
    emit(allocate_float_atom, call(fun() -> file:allocate(Fd, 1.0, nope) end)),
    emit(allocate_big, call(fun() -> file:allocate(Fd, 0, 1 bsl 64) end)),
    emit(allocate_negative, call(fun() -> file:allocate(Fd, -1, 1) end)),
    emit(advise_float, call(fun() -> file:advise(Fd, 1.0, 1, normal) end)),
    emit(advise_big_bad_advice, call(fun() -> file:advise(Fd, 1 bsl 64, 1, bogus) end)),
    emit(advise_atom_bad_advice, call(fun() -> file:advise(Fd, nope, 1, bogus) end)),
    emit(advise_integer_advice, call(fun() -> file:advise(Fd, 0, 1, 7) end)),

    Tag = setelement(1, Fd, wrong_descriptor),
    Module = setelement(2, Fd, wrong_module),
    emit(forged_tag, call(fun() -> prim_file:pread(Tag, 0, 1) end)),
    emit(forged_module, call(fun() -> prim_file:pwrite(Module, 0, <<"x">>) end)),

    Parent = self(),
    spawn(fun() ->
        emit(sibling_pread3, call(fun() -> prim_file:pread(Fd, 0, 1) end)),
        emit(sibling_pread2, call(fun() -> prim_file:pread(Fd, [{0, 1}]) end)),
        emit(sibling_pwrite3, call(fun() -> prim_file:pwrite(Fd, 0, <<"x">>) end)),
        emit(sibling_pwrite2, call(fun() -> prim_file:pwrite(Fd, [{0, <<"x">>}]) end)),
        Parent ! sibling_done
    end),
    receive sibling_done -> ok after 5000 -> erlang:error(sibling_timeout) end,

    emit(prefix_badarg,
         call(fun() -> prim_file:pwrite(Fd, [{0, <<"P">>}, {1, [256]}]) end)),
    emit(after_badarg, call(fun() -> prim_file:pread(Fd, 0, 2) end)),
    emit(prefix_function_clause,
         call(fun() -> prim_file:pwrite(Fd, [{1, <<"R">>}, malformed]) end)),
    emit(after_function_clause, call(fun() -> prim_file:pread(Fd, 0, 2) end)),
    emit(prefix_einval,
         call(fun() -> prim_file:pwrite(Fd, [{2, <<"S">>}, {-1, <<"T">>}]) end)),
    emit(after_einval, call(fun() -> prim_file:pread(Fd, 0, 4) end)),

    ok = prim_file:close(Fd),
    emit(closed_empty_pread, call(fun() -> prim_file:pread(Fd, []) end)),
    emit(closed_empty_pwrite, call(fun() -> prim_file:pwrite(Fd, []) end)),
    emit(closed_pread, call(fun() -> prim_file:pread(Fd, [{0, 1}]) end)),
    emit(closed_pwrite, call(fun() -> prim_file:pwrite(Fd, [{0, <<"x">>}]) end)),
    emit(final_file, call(fun() -> file:read_file(Path) end)),
    ok = file:write_file(Path, <<"abcdef">>),
    emit(cached_pwrite,
         {cached_write(Path, scalar), cached_write(Path, bad_scalar),
          cached_write(Path, empty), cached_write(Path, bad_list)}),
    emit(indirect_read, indirect_read(Dir)),
    emit(read_line, read_lines(Dir)),
    file:delete(Path),
    halt(0).

indirect_read(Dir) ->
    Path = filename:join(Dir, "indirect.bin"),
    Headers = <<3:32,64:32, 5:32,64:32, 0:32,64:32,
                4:32,999:32, 16#80000000:32,64:32>>,
    ok = file:write_file(Path, <<Headers/binary, 0:192, "abc">>),
    {ok, Fd} = file:open(Path, [raw, binary, read]),
    {ok, 2} = prim_file:position(Fd, 2),
    Result = {prim_file:ipread_s32bu_p32bu(Fd, 0, 3),
              prim_file:ipread_s32bu_p32bu(Fd, 8, 5),
              prim_file:ipread_s32bu_p32bu(Fd, 16, 0),
              prim_file:ipread_s32bu_p32bu(Fd, 24, 4),
              prim_file:ipread_s32bu_p32bu(Fd, 32, infinity),
              prim_file:ipread_s32bu_p32bu(Fd, 60, infinity),
              prim_file:ipread_s32bu_p32bu(Fd, 0, -1),
              prim_file:ipread_s32bu_p32bu(Fd, 0, 2),
              prim_file:position(Fd, cur)},
    ok = prim_file:close(Fd),
    ok = file:delete(Path),
    Result.

read_lines(Dir) ->
    Path = filename:join(Dir, "lines.txt"),
    ok = file:write_file(Path, <<"ab\r\ncd\nlast">>),
    {ok, Fd} = file:open(Path, [raw, binary, read]),
    Lines = [prim_file:read_line(Fd) || _ <- lists:seq(1, 4)],
    ok = prim_file:close(Fd),
    ok = file:delete(Path),
    Lines.

cached_write(Path, Mode) ->
    {ok, Fd} = file:open(Path, [raw, binary, read, write, {read_ahead, 2}]),
    {ok, <<"ab">>} = prim_file:read(Fd, 2),
    Write = case Mode of
        scalar -> call(fun() -> prim_file:pwrite(Fd, 0, <<"a">>) end);
        bad_scalar -> call(fun() -> prim_file:pwrite(Fd, 0, [256]) end);
        empty -> call(fun() -> prim_file:pwrite(Fd, []) end);
        bad_list -> call(fun() -> prim_file:pwrite(Fd, [{0, [256]}]) end)
    end,
    Read = prim_file:read(Fd, 2),
    ok = prim_file:close(Fd),
    {Write, Read}.

call(Fun) ->
    try Fun() of
        Value -> {return, Value}
    catch
        Class:Reason -> {exception, Class, Reason}
    end.

emit(Tag, Value) ->
    io:format("~p|~0p~n", [Tag, Value]).
"#;

#[test]
fn prim_file_pread_pwrite_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("prim-file-positioned", ".escript", DRIVER);
    let otp_dir = support::tempdir("prim-file-positioned-otp");
    let dream_dir = support::tempdir("prim-file-positioned-dream");
    let otp_arg = otp_dir.to_string_lossy();
    let dream_arg = dream_dir.to_string_lossy();

    let otp = run_otp_escript(&otp_root, &script, &[otp_arg.as_ref()]);
    let dream = run_dream_escript(&otp_root, &script, &[dream_arg.as_ref()]);
    let expected = result_lines(&otp);
    let actual = result_lines(&dream);

    assert_eq!(
        expected.len(),
        43,
        "OTP positioned-I/O oracle incomplete:\n{otp}"
    );
    assert_result_lines_match(&actual, &expected, &dream, "prim_file positioned I/O");
}

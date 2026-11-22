//! `prim_file:read/2` validates its descriptor before classifying `Size`.
//!
//! OTP's Erlang wrapper owns more of the observable result than the NIF does.
//! `prim_file:read/2` first calls `get_fd_data_for_read/1`, then dispatches in
//! `read_1/5` (`erts/preloaded/src/prim_file.erl`). With an empty read-ahead
//! buffer, negative integers and non-positive floats reach
//! `prim_buffer:read/2` and become `{error, badarg}`. A non-number raises
//! `badarith` while evaluating `RASz + RSz`. Positive floats and positive
//! integers outside `Sint64` reach `read_nif/2` and become `{error, einval}`.
//! A `Sint64` size which cannot be allocated becomes `{error, enomem}` in
//! `prim_file_nif.c::read_nif_impl`.
//!
//! The battery executes the registered BIF on pinned OTP and DREAM. Mixed
//! invalid descriptor, controller, access-mode, and size rows prove error
//! precedence. Append-only and exclusive-only rows pin the split between
//! OTP's default wrapper read admission and the write-only host descriptor.
//! A normal read after every rejected size proves that classification and
//! failed allocation do not advance the file.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir]) ->
    Path = filename:join(Dir, "read-size.bin"),
    WritePath = filename:join(Dir, "write-only.bin"),
    AppendPath = filename:join(Dir, "append-only.bin"),
    ExclusivePath = filename:join(Dir, "exclusive-only.bin"),
    ok = file:write_file(Path, <<"abcdefghij">>),
    ok = file:write_file(AppendPath, <<"append-data">>),
    {ok, Fd} = file:open(Path, [raw, binary, read]),

    BadSizes = [
        {atom, not_a_number},
        {tuple, {1}},
        {list, "10"},
        {negative, -1},
        {int64_min, -(1 bsl 63)},
        {below_int64_min, -(1 bsl 63) - 1},
        {negative_float, -1.0},
        {negative_zero_float, -0.0},
        {zero_float, 0.0},
        {positive_float, 4.0},
        {above_int64_max, 1 bsl 63},
        {int64_max, (1 bsl 63) - 1}
    ],
    emit(bad_sizes, [{Tag, call(fun() -> prim_file:read(Fd, Size) end)}
                     || {Tag, Size} <- BadSizes]),

    %% Every rejected size, including the failed maximum allocation, leaves
    %% the file position at zero. An integer zero also returns without moving.
    Zero = call(fun() -> prim_file:read(Fd, 0) end),
    Four = call(fun() -> prim_file:read(Fd, 4) end),
    emit(after_bad_sizes, {Zero, Four}),

    %% `get_fd_data_for_read/1` rejects a descriptor whose mode map has no
    %% read buffer before `read_1/5` can inspect Size. The maximum signed size
    %% also proves this path performs no allocation before returning `ebadf`.
    {ok, WriteFd} = file:open(WritePath, [raw, binary, write]),
    WriteOnlySizes = [{zero, 0} | BadSizes] ++ [{ordinary, 1}],
    emit(write_only, [{Tag, call(fun() -> prim_file:read(WriteFd, Size) end)}
                      || {Tag, Size} <- WriteOnlySizes]),

    %% `append` and `exclusive` imply write access in the NIF translator, but
    %% `build_fd_data/5` ignores them and retains the default read buffer.
    %% Wrapper-level size handling therefore precedes the host `ebadf`.
    {ok, AppendFd} = file:open(AppendPath, [raw, binary, append]),
    {ok, ExclusiveFd} = file:open(ExclusivePath, [raw, binary, exclusive]),
    WrapperDefaultModes = [
        {append, [
            {zero, call(fun() -> prim_file:read(AppendFd, 0) end)},
            {atom, call(fun() -> prim_file:read(AppendFd, not_a_number) end)},
            {positive, call(fun() -> prim_file:read(AppendFd, 1) end)}
        ]},
        {exclusive, [
            {zero, call(fun() -> prim_file:read(ExclusiveFd, 0) end)},
            {atom, call(fun() -> prim_file:read(ExclusiveFd, not_a_number) end)},
            {positive, call(fun() -> prim_file:read(ExclusiveFd, 1) end)}
        ]}
    ],
    emit(wrapper_default_modes, WrapperDefaultModes),

    InvalidFd = [
        {badarith_size, call(fun() -> prim_file:read(not_a_descriptor, not_a_number) end)},
        {badarg_size, call(fun() -> prim_file:read(not_a_descriptor, -1) end)},
        {einval_size, call(fun() -> prim_file:read(not_a_descriptor, 4.0) end)}
    ],
    emit(invalid_descriptor, InvalidFd),

    Parent = self(),
    spawn(fun() ->
        Parent ! {wrong_owner, [
            {badarith_size, call(fun() -> prim_file:read(Fd, not_a_number) end)},
            {badarg_size, call(fun() -> prim_file:read(Fd, -1) end)},
            {einval_size, call(fun() -> prim_file:read(Fd, 4.0) end)},
            {ordinary_size, call(fun() -> prim_file:read(Fd, 1) end)},
            {write_only_bad_size,
             call(fun() -> prim_file:read(WriteFd, not_a_number) end)}
        ]}
    end),
    WrongOwner = receive
        {wrong_owner, Results} -> Results
    after 5000 ->
        erlang:error(wrong_owner_timeout)
    end,
    emit(wrong_owner, WrongOwner),

    %% A rejected write still resets the wrapper's cached read position.
    {ok, AheadFd} = file:open(Path, [raw, binary, read, write, {read_ahead, 8}]),
    AheadFirst = prim_file:read(AheadFd, 2),
    InvalidWrite = prim_file:write(AheadFd, invalid_iodata),
    ok = file:write_file(Path, <<"0123456789">>),
    AheadAfterWrite = prim_file:read(AheadFd, 2),
    AheadPosition = prim_file:position(AheadFd, cur),
    ok = file:close(AheadFd),
    LinePath = filename:join(Dir, "read-ahead-line.bin"),
    ok = file:write_file(LinePath, <<"a\r\nb\r\ntrail">>),
    {ok, LineFd} = file:open(LinePath, [raw, binary, read, {read_ahead, 32}]),
    FirstLine = prim_file:read_line(LineFd),
    ok = file:close(LineFd),
    CachedLine = prim_file:read_line(LineFd),
    CachedTail = prim_file:read(LineFd, 4),
    ok = file:delete(LinePath),
    emit(read_ahead_reset, {AheadFirst, InvalidWrite, AheadAfterWrite, AheadPosition,
                           {FirstLine, CachedLine, CachedTail}}),

    ok = file:close(ExclusiveFd),
    ok = file:close(AppendFd),
    ok = file:close(WriteFd),
    ok = file:close(Fd),
    Closed = [
        {zero, call(fun() -> prim_file:read(Fd, 0) end)},
        {negative, call(fun() -> prim_file:read(Fd, -1) end)},
        {badarith, call(fun() -> prim_file:read(Fd, not_a_number) end)},
        {ordinary, call(fun() -> prim_file:read(Fd, 1) end)}
    ],
    emit(closed, Closed),
    ok = file:delete(Path),
    ok = file:delete(WritePath),
    ok = file:delete(AppendPath),
    ok = file:delete(ExclusivePath),
    halt(0).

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
fn prim_file_read_size_and_descriptor_order_match_otp() {
    let Some(otp_root) = otp_root() else {
        eprintln!(
            "skip: prim_file_read_size_and_descriptor_order_match_otp requires mise OTP 29.0.5"
        );
        return;
    };
    let script = support::executable_tempfile("prim-file-read-size", ".escript", DRIVER);
    let otp_dir = support::tempdir("prim-file-read-size-otp");
    let dream_dir = support::tempdir("prim-file-read-size-dream");
    let otp_arg = otp_dir.to_string_lossy();
    let dream_arg = dream_dir.to_string_lossy();

    let otp = run_otp_escript(&otp_root, &script, &[otp_arg.as_ref()]);
    let dream = run_dream_escript(&otp_root, &script, &[dream_arg.as_ref()]);
    let expected = result_lines(&otp);
    let actual = result_lines(&dream);

    assert_eq!(
        expected.len(),
        8,
        "OTP read-size oracle was incomplete:\n{otp}"
    );
    assert_result_lines_match(&actual, &expected, &dream, "prim_file read size");
}

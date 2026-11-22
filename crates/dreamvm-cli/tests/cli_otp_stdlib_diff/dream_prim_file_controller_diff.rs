//! Raw `prim_file` operations qualify the current descriptor Data owner.
//!
//! OTP stores `self()` beside the native handle. An unchanged descriptor
//! received by a sibling raises `error:not_on_controlling_process` before
//! filesystem effects. Copying Data and replacing its owner changes that
//! qualification; its current handle and read buffer remain authoritative.
//! The original resource's owner-death hook still belongs to its opener.
//!
//! The escript body is compiled to real BEAM bytecode by the pinned OTP toolchain
//! and run unchanged on OTP and DREAM. The oracle covers the shared extraction
//! seam, both descriptors of `copy/3`, successful owner operations, and the
//! closed-descriptor tombstone.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir]) ->
    Src = filename:join(Dir, "controller-src.bin"),
    Dst = filename:join(Dir, "controller-dst.bin"),
    ok = file:write_file(Src, <<"abcdef\n">>),
    {ok, SFd} = file:open(Src, [raw, binary, read, write]),
    {ok, DFd} = file:open(Dst, [raw, binary, write]),

    %% Owner success before and after scheduler-visible work proves that the
    %% identity is process provenance, not a scheduler/thread-local slot key.
    emit(owner_pread, call(fun() -> prim_file:pread(SFd, 0, 1) end)),
    emit(owner_get_handle, call(fun() ->
        Handle = prim_file:get_handle(SFd),
        {is_binary(Handle), byte_size(Handle)}
    end)),
    emit(owner_handle_metadata, call(fun() ->
        {ok, Info} = prim_file:read_handle_info(SFd, [{time, posix}]),
        {element(2, Info), is_integer(element(5, Info)),
         prim_file:read_handle_info(SFd, [time]),
         prim_file:read_handle_info(SFd, [{time, bogus}]),
         call(fun() -> prim_file:read_handle_info(bogus, bogus) end),
         prim_file:read_handle_info(bogus)}
    end)),
    lists:foreach(fun(_) -> erlang:yield() end, lists:seq(1, 20)),
    emit(owner_pwrite, call(fun() -> prim_file:pwrite(DFd, 0, <<"z">>) end)),

    emit(arbitrary_handle, call(fun() ->
        Data = element(3, SFd),
        Copied = setelement(3, SFd, Data#{handle => arbitrary_handle}),
        prim_file:internal_get_nif_resource(Copied)
    end)),

    Parent = self(),
    spawn(fun() ->
        Cases = [
            {read, fun() -> prim_file:read(SFd, 1) end},
            {write, fun() -> prim_file:write(DFd, <<"x">>) end},
            {pread, fun() -> prim_file:pread(SFd, 0, 1) end},
            {pwrite, fun() -> prim_file:pwrite(DFd, 0, <<"x">>) end},
            {position, fun() -> prim_file:position(SFd, bof) end},
            {sync, fun() -> prim_file:sync(DFd) end},
            {datasync, fun() -> prim_file:datasync(DFd) end},
            {truncate, fun() -> prim_file:truncate(DFd) end},
            {advise, fun() -> prim_file:advise(SFd, 0, 1, normal) end},
            {allocate, fun() -> prim_file:allocate(DFd, 0, 1) end},
            {read_line, fun() -> prim_file:read_line(SFd) end},
            {read_handle_info, fun() -> prim_file:read_handle_info(SFd) end},
            {ipread, fun() -> prim_file:ipread_s32bu_p32bu(SFd, 0, 1) end},
            {get_handle, fun() -> prim_file:get_handle(SFd) end},
            {copy, fun() -> prim_file:copy(SFd, DFd, infinity) end},
            {close, fun() -> prim_file:close(SFd) end}
        ],
        [emit(Tag, call(Fun)) || {Tag, Fun} <- Cases],
        emit(copied_data, call(fun() ->
            Data = element(3, SFd),
            Copied = setelement(3, SFd, Data#{owner => self()}),
            SameResource = prim_file:internal_get_nif_resource(Copied)
                           =:= maps:get(handle, Data),
            OtherHandle = maps:get(handle, element(3, DFd)),
            Other = setelement(3, Copied,
                               (element(3, Copied))#{handle => OtherHandle}),
            {ok, Info} = prim_file:read_handle_info(Other),
            {SameResource, prim_file:pread(Copied, 0, 1),
             element(2, Info)}
        end)),
        Parent ! sibling_done
    end),
    receive sibling_done -> ok after 5000 -> erlang:error(sibling_timeout) end,

    %% Rejected sibling writes/copy/truncate/close must not have changed the
    %% destination or revoked the owner's handle.
    emit(unlinked_handle_metadata, call(fun() ->
        case os:type() of
            {unix, _} ->
                ok = file:delete(Src),
                {ok, Info} = prim_file:read_handle_info(SFd),
                {element(2, Info) =:= 7, element(9, Info) =:= 0,
                 prim_file:read_handle_info(SFd, [{time, bogus}])};
            _ -> {true, true, {error, badarg}}
        end
    end)),
    emit(owner_src_close, call(fun() -> prim_file:close(SFd) end)),
    emit(closed_handle_metadata, call(fun() ->
        {prim_file:read_handle_info(SFd),
         prim_file:read_handle_info(SFd, [{time, bogus}])}
    end)),
    emit(stale_src_close, call(fun() -> prim_file:close(SFd) end)),
    emit(owner_dst_close, call(fun() -> prim_file:close(DFd) end)),
    emit(owner_dst_file, call(fun() -> file:read_file(Dst) end)),
    file:delete(Src),
    file:delete(Dst),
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
fn prim_file_controller_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("prim-file-controller", ".escript", DRIVER);
    let otp_dir = support::tempdir("prim-file-controller-otp");
    let dream_dir = support::tempdir("prim-file-controller-dream");
    let otp_arg = otp_dir.to_string_lossy();
    let dream_arg = dream_dir.to_string_lossy();

    let otp = run_otp_escript(&otp_root, &script, &[otp_arg.as_ref()]);
    let dream = run_dream_escript(&otp_root, &script, &[dream_arg.as_ref()]);
    let expected = result_lines(&otp);
    let actual = result_lines(&dream);

    assert_eq!(
        expected.len(),
        28,
        "OTP controller oracle was incomplete:\n{otp}"
    );
    assert_result_lines_match(&actual, &expected, &dream, "prim_file controller");
}

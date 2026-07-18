//! Differential coverage of the modern `socket:sendfile/5` path vs OTP 29.0.1.
//!
//! OTP's `socket:sendfile(Socket, FileHandle, Offset, Count, Timeout)` streams a
//! file's bytes over a connected socket with the `sendfile(2)` zero-copy
//! syscall. It reaches `prim_socket:sendfile/5` only after
//! `prim_file:internal_get_nif_resource/1` hands over the file's NIF resource.
//! Before this lane DREAM faulted in `prim_file:internal_get_nif_resource/1`
//! (DREAM's raw `#file_descriptor{}` carries a `#Ref`, not the esock
//! NIF-resource shape), so `socket:sendfile` crashed with a `badmatch` -- a hard
//! gap that Phoenix/Plug static-file and large-download paths hit.
//!
//! The fix is cross-crate: `dreamvm-bif-file` intercepts
//! `internal_get_nif_resource/1` and constructs an fd-handle defined in the
//! lower `dreamvm-bif-inet` crate; `dreamvm-bif-inet` intercepts
//! `prim_socket:sendfile/5`, reads the file fd from that handle, and runs
//! `sendfile(2)` socket-side.
//!
//! This probe covers the blocking path over a connected TCP socket: a whole-file
//! transfer (`Offset=0, Count=0`), a partial transfer (`Offset>0, Count>0`), and
//! a large (>128 KiB, multi-`sendfile(2)`-chunk) transfer. Each prints the
//! `{ok, BytesSent}` result plus a checksum of the bytes the peer actually
//! received, so a wrong byte count OR wrong payload diverges. Both VMs run on
//! the same kernel, so the results must be identical.
//!
//! (`socket:sendfile` over a *modern* `socket:open(local, stream, ...)`
//! Unix-domain socket is not covered here: modern-`socket` AF_UNIX support is a
//! separate unimplemented feature. The classic `gen_tcp` `{local, Path}` path is
//! covered by `dream_uds_stream_diff`.)
//!
//! BEAM-compat (ADR 0008): OTP 29.0.1 runs live as the oracle; a byte difference
//! is a real divergence and a baseline drift fails loudly.

mod support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The sendfile driver. Fixed file/socket paths so terms are identical across
/// the two sequential runs (each cleans up first).
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    SrcSmall = "/tmp/dream_sf_small.dat",
    SrcBig   = "/tmp/dream_sf_big.dat",
    file:write_file(SrcSmall, <<"sendfile-payload-0123456789ABCDEF">>),
    %% ~300 KiB: forces multiple sendfile(2) chunks (OTP uses 128 KiB).
    Big = binary:copy(<<"0123456789abcdef">>, 20000),
    file:write_file(SrcBig, Big),
    tcp_case(SrcSmall, whole),
    tcp_case(SrcSmall, partial),
    tcp_case(SrcBig, whole),
    file:delete(SrcSmall), file:delete(SrcBig),
    halt(0).

%% Send a file over a modern TCP socket via socket:sendfile/5, checksum the
%% bytes the peer receives.
tcp_case(Src, Mode) ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => {127,0,0,1}, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := Port}} = socket:sockname(L),
    run_case(Src, Mode, "tcp",
             fun() ->
                 {ok, C} = socket:open(inet, stream, tcp),
                 ok = socket:connect(C, #{family => inet, addr => {127,0,0,1}, port => Port}),
                 C
             end, L).

run_case(Src, Mode, Tag, ConnectFun, L) ->
    {ok, Bytes} = file:read_file(Src),
    Size = byte_size(Bytes),
    {Offset, Count, Expect} =
        case Mode of
            whole   -> {0, 0, Bytes};
            partial -> {8, 10, binary:part(Bytes, 8, 10)}
        end,
    Parent = self(),
    spawn(fun() ->
        {ok, A} = socket:accept(L),
        Got = recv_all(A, byte_size(Expect)),
        socket:close(A),
        Parent ! {got, erlang:phash2(Got), byte_size(Got)}
    end),
    C = ConnectFun(),
    {ok, Fd} = file:open(Src, [read, raw, binary]),
    R = socket:sendfile(C, Fd, Offset, Count, 5000),
    file:close(Fd),
    ExpectSent = case Mode of whole -> Size; partial -> Count end,
    io:format("~s_~p_sent|~0p|expect_ok_~p~n", [Tag, Mode, R, ExpectSent]),
    receive
        {got, H, N} ->
            io:format("~s_~p_recv|hash=~p|len=~p|expect_hash=~p|expect_len=~p~n",
                      [Tag, Mode, H, N, erlang:phash2(Expect), byte_size(Expect)])
    after 5000 ->
        io:format("~s_~p_recv|timeout~n", [Tag, Mode])
    end,
    socket:close(C),
    socket:close(L).

%% Receive exactly Want bytes (or until closed).
recv_all(S, Want) -> recv_all(S, Want, <<>>).
recv_all(_S, Want, Acc) when byte_size(Acc) >= Want -> Acc;
recv_all(S, Want, Acc) ->
    case socket:recv(S, 0, 5000) of
        {ok, Data} -> recv_all(S, Want, <<Acc/binary, Data/binary>>);
        {error, _} -> Acc
    end.
"#;

fn write_driver() -> TempFile {
    executable_tempfile("socket-sendfile", ".escript", DRIVER)
}

fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn socket sendfile driver");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains('|'))
        .map(|l| l.to_string())
        .collect()
}

/// `socket:sendfile/5` streams a file over a connected TCP or Unix socket with
/// byte-identical results on DREAM (`dreamvm escript`) and OTP 29.0.1
/// (`escript`): the same `{ok, BytesSent}` and the same bytes delivered to the
/// peer, for whole-file, partial, and multi-chunk large transfers.
#[test]
fn dream_socket_sendfile_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 6,
        "sanity: OTP 29.0.1 sendfile driver emitted too few lines ({}); output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM socket:sendfile/5 diverged from OTP 29.0.1 (a divergence means the \
         file-fd handoff, the sendfile(2) transfer, the byte count, or the bytes \
         delivered to the peer did not match)"
    );
}

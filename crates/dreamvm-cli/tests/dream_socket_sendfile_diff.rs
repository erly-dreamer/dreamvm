//! Differential coverage of the modern `socket:sendfile/5` path vs OTP 29.0.5.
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
//! The probes cover both public modes over a connected TCP socket. The ordinary
//! deadline path exercises a whole-file transfer (`Offset=0, Count=0`), a
//! partial transfer (`Offset>0, Count>0`), and a large (>128 KiB) transfer. The
//! nowait path forces TCP backpressure, bounds the initial return time, verifies
//! the public sendfile select token and byte index, follows repeated `/4`
//! continuations, and compares the delivered bytes. Both VMs run on the same
//! kernel, so their normalized results must be identical.
//!
//! Modern `socket:open(local, stream, ...)` deadline and nowait sendfile calls
//! are covered by `dream_socket_module_diff`; the classic `gen_tcp`
//! `{local, Path}` path is covered by `dream_uds_stream_diff`.
//!
//! BEAM-compat (ADR 0008): OTP 29.0.5 runs live as the oracle; a byte difference
//! is a real divergence and a baseline drift fails loudly.

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, scaled, tool_bin};

/// How long the pinned OTP's leg of a driver may run.
///
/// A flat constant, because the oracle is the pinned installation and DREAM's
/// build profile does not touch it. Measured on an otherwise quiet host: 2.34s
/// for the nowait driver.
const OTP_LEG: Duration = Duration::from_secs(30);

/// How long DREAM's leg of a driver may run, before scaling for the build.
///
/// This leg runs BEAM code on DREAM's interpreter, so it pays the debug
/// build's penalty and takes `scaled`. Measured on an otherwise quiet host for
/// the nowait driver: 2.0s in a release build against 18.0s in a debug one, a
/// ratio of 9.0, which is what `timeout_scale` already assumes. Six seconds is
/// three times the release measurement, and at the debug scale it is 60s
/// against a measured 18s.
///
/// The bound this replaces was a flat 25s shared by both legs, which is 1.4x
/// the debug measurement. That is not a margin: under an ordinary parallel
/// sweep the leg crossed it, and because the bound is an external `timeout`
/// the leg was SIGTERMed with no output at all, so the failure read as
/// "DREAM produced nothing" rather than as a deadline. Confirmed by
/// measurement rather than inferred: the same test passed at 25.3s and 23.4s
/// on a quiet host and failed at 27.9s beside a saturating workload.
const DREAM_LEG_BASE: Duration = Duration::from_secs(6);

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

/// Exercise the public nowait continuation path under TCP
/// backpressure. The ordinary `socket:send/4` prefill fills the send queue.
/// ACK timing can permit partial progress before the first sendfile select,
/// which OTP's `essio_sendfile` reports as its accumulated byte count. The
/// continuation starts at that count. A deliberately paced receiver forces
/// repeated select/retry cycles before the complete payload arrives.
const NOWAIT_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Src = "/tmp/dream_sf_nowait.dat",
    FileBytes = binary:copy(<<"0123456789abcdef">>, 4 * 1024),
    FileSize = byte_size(FileBytes),
    ok = file:write_file(Src, FileBytes),
    {ok, L} = socket:open(inet, stream, tcp),
    %% Establish the receive window before the handshake instead of shrinking
    %% the accepted socket's negotiated window while writes are possible.
    ok = socket:setopt(L, socket, rcvbuf, 4096),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := Port}} = socket:sockname(L),
    Parent = self(),
    Receiver = spawn(fun() ->
        {ok, A} = socket:accept(L),
        ok = socket:setopt(A, socket, rcvbuf, 4096),
        Parent ! accepted_configured,
        receive {expect, Total, Prefix} ->
            receive go -> ok end,
            Got = recv_slow(A, Total, <<>>),
            Payload = binary:part(Got, Prefix, byte_size(Got) - Prefix),
            Parent ! {received, byte_size(Got), erlang:phash2(Payload)}
        end,
        ok = socket:close(A)
    end),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:setopt(C, socket, sndbuf, 4096),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
    receive accepted_configured -> ok after 5000 -> error(accept_config_timeout) end,

    %% Fill the socket without letting the peer read.  Cancelling the ordinary
    %% send's readiness registration leaves only the already-written prefix.
    PrefixChunk = <<0:(16 * 1024 * 1024 * 8)>>,
    {PrefixBytes, FillCancel} = fill_sendq(C, PrefixChunk, 0, 0),
    Receiver ! {expect, PrefixBytes + FileSize, PrefixBytes},
    %% The delayed fallback keeps the pre-fix blocking implementation from
    %% hanging forever; it still fails the immediate-return bound and shape.
    spawn(fun() -> timer:sleep(1500), Receiver ! go end),

    {ok, Fd} = file:open(Src, [read, raw, binary]),
    T0 = erlang:monotonic_time(millisecond),
    First = socket:sendfile(C, Fd, 0, FileSize, nowait),
    Elapsed = erlang:monotonic_time(millisecond) - T0,
    {FirstShape, TotalSent, Selects} =
        case First of
            {select, {{select_info, sendfile, H} = Info, FirstSent}}
              when is_reference(H), is_integer(FirstSent),
                   0 =< FirstSent, FirstSent < FileSize ->
                %% essio_sendfile reports all progress before EAGAIN. TCP ACKs
                %% can free capacity between the fill and this first call.
                Receiver ! go,
                {true, continue_sendfile(C, Info, FirstSent, FileSize - FirstSent, 1), count_selects()};
            Other ->
                Receiver ! go,
                {Other, result_bytes(Other), 0}
        end,
    Recv = receive
        {received, N, Hash} ->
            {N =:= PrefixBytes + FileSize, Hash =:= erlang:phash2(FileBytes)}
    after 15000 -> timeout
    end,

    %% Public validation and a continuation with no active native sendfile.
    BadTag = case socket:sendfile(C, {select_info, recv, make_ref()}, 0, 1, nowait) of
                 {error, {invalid, {select_info, recv, Ref}}} when is_reference(Ref) -> true;
                 _ -> false
             end,
    BadOffset = catch socket:sendfile(C, Fd, nope, 1, nowait),
    BadCount = catch socket:sendfile(C, Fd, 0, -1, nowait),
    NoState = catch socket:sendfile(
                      C, {select_info, sendfile, make_ref()}, 0, 1, nowait),

    io:format("nowait|first=~0p|elapsed_lt_1000=~p|sent=~p|selects_gt_1=~p|recv=~0p|fill_cancel=~p~n",
              [FirstShape, Elapsed < 1000, TotalSent, Selects > 1, Recv, FillCancel]),
    io:format("invalid|tag=~p|offset_badarg=~p|count_badarg=~p|nostate=~0p~n",
              [BadTag, is_badarg(BadOffset), is_badarg(BadCount), normalize_nostate(NoState)]),

    ok = file:close(Fd),
    ok = socket:close(C), ok = socket:close(L), ok = file:delete(Src),
    halt(0).

fill_sendq(_S, _Bin, Total, 100) -> {Total, capped};
fill_sendq(S, Bin, Total, Iter) ->
    case socket:send(S, Bin, [], nowait) of
        ok -> fill_sendq(S, Bin, Total + byte_size(Bin), Iter + 1);
        {select, {{select_info, {send, _}, _} = Info, Rest}}
          when is_binary(Rest) ->
            Written = byte_size(Bin) - byte_size(Rest),
            Cancel = socket:cancel(S, Info),
            case Written of
                0 -> {Total, Cancel};
                _ -> fill_sendq(S, Bin, Total + Written, Iter + 1)
            end;
        {select, {select_info, {send, _}, _} = Info} ->
            {Total, socket:cancel(S, Info)}
    end.

continue_sendfile(S, Info, Offset, Remaining, Selects) ->
    {select_info, sendfile, Handle} = Info,
    receive
        {'$socket', S, select, Handle} -> ok
    after 5000 -> error(sendfile_select_timeout)
    end,
    case socket:sendfile(S, Info, Offset, Remaining, nowait) of
        {ok, N} -> put(sf_selects, Selects), Offset + N;
        {select, {{select_info, sendfile, H} = Next, N}}
          when is_reference(H), is_integer(N), N >= 0 ->
            continue_sendfile(S, Next, Offset + N, Remaining - N, Selects + 1)
    end.

count_selects() ->
    case get(sf_selects) of undefined -> 0; N -> N end.

result_bytes({ok, N}) -> N;
result_bytes(_) -> -1.

recv_slow(_S, Want, Acc) when byte_size(Acc) >= Want -> Acc;
recv_slow(S, Want, Acc) ->
    case socket:recv(S, erlang:min(16384, Want - byte_size(Acc)), [], 5000) of
        {ok, Bin} -> recv_slow(S, Want, <<Acc/binary, Bin/binary>>);
        {error, _} -> Acc
    end.

is_badarg({'EXIT', {badarg, _}}) -> true;
is_badarg({'EXIT', {{badarg, _}, _}}) -> true;
is_badarg(_) -> false.

normalize_nostate({'EXIT', {{invalid, state}, _}}) -> invalid_state;
normalize_nostate({'EXIT', {invalid, state}}) -> invalid_state;
normalize_nostate(Other) -> Other.
"#;

fn write_driver() -> TempFile {
    executable_tempfile("socket-sendfile", ".escript", DRIVER)
}

fn write_nowait_driver() -> TempFile {
    executable_tempfile("socket-sendfile-nowait", ".escript", NOWAIT_DRIVER)
}

fn run_driver(
    bin: &Path,
    prefix_args: &[&str],
    script: &Path,
    otp_root: &Path,
    limit: Duration,
) -> Vec<String> {
    let out = Command::new("timeout")
        .arg(limit.as_secs().to_string())
        .arg(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn socket sendfile driver");
    assert!(
        out.status.success(),
        "socket sendfile driver failed with {} within {:?}:\nstdout:\n{}\nstderr:\n{}",
        out.status,
        limit,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains('|') && !l.trim_start().starts_with('%'))
        .map(|l| l.to_string())
        .collect()
}

/// `socket:sendfile/5` streams a file over a connected TCP socket with
/// byte-identical results on DREAM (`dreamvm escript`) and OTP 29.0.5
/// (`escript`): the same `{ok, BytesSent}` and the same bytes delivered to the
/// peer, for whole-file, partial, and multi-chunk large transfers.
#[test]
fn dream_socket_sendfile_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(
        &tool_bin(&otp_root, "escript"),
        &[],
        &script,
        &otp_root,
        OTP_LEG,
    );
    assert!(
        otp_lines.len() >= 6,
        "sanity: OTP 29.0.5 sendfile driver emitted too few lines ({}); output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(
        &dream_bin(),
        &["escript"],
        &script,
        &otp_root,
        scaled(DREAM_LEG_BASE),
    );
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM socket:sendfile/5 diverged from OTP 29.0.5 (a divergence means the \
         file-fd handoff, the sendfile(2) transfer, the byte count, or the bytes \
         delivered to the peer did not match)"
    );
}

/// `socket:sendfile/5` in nowait mode returns a public sendfile select token
/// immediately under backpressure, continues through `prim_socket:sendfile/4`
/// across repeated readiness messages, and ultimately reports/delivers the
/// same bytes as pinned OTP.  Public validation shapes are compared in the
/// same real-BEAM run.
#[test]
fn dream_socket_sendfile_nowait_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_nowait_driver();
    let otp_lines = run_driver(
        &tool_bin(&otp_root, "escript"),
        &[],
        &script,
        &otp_root,
        OTP_LEG,
    );
    assert_eq!(
        otp_lines.len(),
        2,
        "sanity: OTP 29.0.5 nowait sendfile driver failed:\n{}",
        otp_lines.join("\n")
    );
    let dream_lines = run_driver(
        &dream_bin(),
        &["escript"],
        &script,
        &otp_root,
        scaled(DREAM_LEG_BASE),
    );
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM socket:sendfile nowait/continuation behavior diverged from OTP 29.0.5"
    );
}

//! Differential: active-mode `{packet, http | http_bin}` delivery vs the pinned OTP
//! (task #60).
//!
//! A socket in `{packet, http}` / `{packet, http_bin}` + `{active, true}` mode
//! delivers each parsed HTTP line to the owner mailbox as `{http, Socket, Parsed}`
//! (`inet_drv.c` `http_request_inetdrv` / `http_response_inetdrv` /
//! `http_header_inetdrv` / `http_eoh_inetdrv`). DREAM builds those `Parsed` tuples
//! at delivery from the parsed structure the reader task ships
//! (`SocketMessage::FramedHttp`), deferred off the reader task so the `http`-mode
//! charlist string fields cons in bounded owner turns rather than the off-slot
//! immortal `Box`-RAII form the Cheney GC never reclaims. This test locks that
//! the deferred build produces terms byte-identical
//! to OTP's: it runs one escript under both OTP `escript` and `dreamvm escript`,
//! collecting the delivered `Parsed` terms (the socket handle stripped, since it
//! differs per run) and `~w`-formatting them, then byte-compares. Both VMs format
//! through the same OTP `io_lib`, so an identical printed line means identical
//! delivered terms.
//!
//! Skips when the reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// One escript that drives four active-mode HTTP exchanges and prints the
/// collected `Parsed` terms (socket handle stripped) for each. Exercises: a
/// request line with an abs_path + query, a known header (`Host`, FieldNum 14),
/// an unknown header (FieldNum 0), end-of-headers; a status line
/// (`http_response`); and an `absoluteURI` request-target (host + port + path).
/// `http` renders string fields as charlists, `http_bin` as binaries.
const PROBE_HTTP_ACTIVE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}, {reuseaddr, true}]),
    {ok, Port} = inet:port(L),
    Req = <<"GET /path?q=1 HTTP/1.1\r\nHost: example.com\r\nX-Custom-Thing: hi there\r\n\r\n">>,
    io:format("http_req=~w~n", [collect(L, Port, http, Req, 4)]),
    io:format("http_bin_req=~w~n", [collect(L, Port, http_bin, Req, 4)]),
    Resp = <<"HTTP/1.1 404 Not Found\r\n\r\n">>,
    io:format("http_resp=~w~n", [collect(L, Port, http, Resp, 2)]),
    AbsUri = <<"GET http://host.com:8080/p HTTP/1.1\r\n\r\n">>,
    io:format("http_absuri=~w~n", [collect(L, Port, http, AbsUri, 2)]),
    LongPath = [$/ | lists:duplicate(1536, $x)],
    LongValue = lists:duplicate(1543, $v),
    LongReq = iolist_to_binary(["GET ", LongPath, " HTTP/1.1\r\n",
                                "X-Long: ", LongValue, "\r\n\r\n"]),
    io:format("http_long_active_n=~w~n",
              [collect_multi(L, Port, http, LongReq, 3)]),
    io:format("http_bin_long_active_n=~w~n",
              [collect_multi(L, Port, http_bin, LongReq, 3)]),
    gen_tcp:close(L),
    halt(0).

collect(L, Port, Mode, Request, N) ->
    Parent = self(),
    spawn(fun() ->
        {ok, S} = gen_tcp:connect({127,0,0,1}, Port,
                                  [binary, {active, false}, {packet, raw}]),
        ok = gen_tcp:send(S, Request),
        timer:sleep(300),
        gen_tcp:close(S),
        Parent ! sender_done
    end),
    {ok, A} = gen_tcp:accept(L, 3000),
    ok = inet:setopts(A, [{packet, Mode}, {active, true}]),
    Msgs = recv_n(A, N, []),
    receive sender_done -> ok after 3000 -> ok end,
    gen_tcp:close(A),
    Msgs.

recv_n(_A, 0, Acc) -> lists:reverse(Acc);
recv_n(A, N, Acc) ->
    receive
        {http, A, Msg} -> recv_n(A, N - 1, [Msg | Acc]);
        {tcp_closed, A} -> lists:reverse(Acc)
    after 3000 -> lists:reverse(Acc)
    end.

collect_multi(L, Port, Mode, Request, ActiveN) ->
    Parent = self(),
    spawn(fun() ->
        {ok, S} = gen_tcp:connect({127,0,0,1}, Port,
                                  [binary, {active, false}, {packet, raw}]),
        ok = gen_tcp:send(S, Request),
        timer:sleep(300),
        gen_tcp:close(S),
        Parent ! sender_done
    end),
    {ok, A} = gen_tcp:accept(L, 3000),
    ok = inet:setopts(A, [{packet, Mode}, {active, ActiveN}]),
    Events = recv_events(A, ActiveN + 1, []),
    receive sender_done -> ok after 3000 -> ok end,
    gen_tcp:close(A),
    Events.

recv_events(_A, 0, Acc) -> lists:reverse(Acc);
recv_events(A, N, Acc) ->
    receive
        {http, A, Msg} -> recv_events(A, N - 1, [summarize(Msg) | Acc]);
        {tcp_passive, A} -> recv_events(A, N - 1, [tcp_passive | Acc]);
        {tcp_closed, A} -> lists:reverse(Acc)
    after 3000 -> lists:reverse(Acc)
    end.

summarize({http_request, Method, {abs_path, Path}, Version}) ->
    {http_request, Method, field_size(Path), Version};
summarize({http_header, Num, Field, Reserved, Value}) ->
    {http_header, Num, Field, field_size(Reserved), field_size(Value)};
summarize(Msg) -> Msg.

field_size(Field) when is_binary(Field) -> byte_size(Field);
field_size(Field) -> length(Field).
"#;

fn write_probe(name: &str, body: &str) -> TempFile {
    executable_tempfile(name, ".escript", body)
}

/// Extract every `Label=Result` line, in order, as `(label, result)` pairs.
fn result_lines(stdout: &str) -> Vec<(&str, &str)> {
    stdout.lines().filter_map(|l| l.split_once('=')).collect()
}

/// Run `script` under both OTP `escript` and `dreamvm escript`. A wall budget guards
/// a stalled active stream so a hang fails loudly instead of blocking the suite.
fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp_out = support::output_bounded(
        Command::new(tool_bin(otp_root, "escript")).arg(script),
        Duration::from_secs(60),
    );
    let dream_out = support::output_bounded(
        Command::new(dream_bin())
            .arg("escript")
            .arg(script)
            .env("DREAMVM_OTP_ROOT", otp_root)
            .env("RUST_LOG", "off"),
        Duration::from_secs(60),
    );
    (
        String::from_utf8_lossy(&otp_out.stdout).into_owned(),
        String::from_utf8_lossy(&dream_out.stdout).into_owned(),
    )
}

/// Active `{packet, http}` / `{packet, http_bin}` delivery: every parsed line
/// DREAM delivers must be byte-identical to OTP's -- the deferred term build
/// (task #60) preserves the exact `{http_request,...}` / `{http_response,...}` /
/// `{http_header,...}` / `http_eoh` tuples, with `http` charlist string fields
/// and `http_bin` binary string fields.
#[test]
#[ignore = "requires the pinned OTP toolchain and spawns escript subprocesses; run via `cargo test -- --ignored` or `just acceptance`"]
fn active_http_delivery_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe("http-active-diff", PROBE_HTTP_ACTIVE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);

    let otp = result_lines(&otp_stdout);
    let dream = result_lines(&dream_stdout);

    assert!(
        !otp.is_empty(),
        "OTP produced no labelled output:\n{otp_stdout}"
    );
    assert_eq!(
        otp.len(),
        6,
        "expected 6 labelled lines from OTP, got:\n{otp_stdout}"
    );
    assert_eq!(
        otp, dream,
        "active {{packet, http*}} delivery diverged from OTP.\nOTP:\n{otp_stdout}\nDREAM:\n{dream_stdout}"
    );
}

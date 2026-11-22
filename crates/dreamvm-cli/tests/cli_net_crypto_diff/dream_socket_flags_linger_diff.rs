//! Differential coverage for modern-socket message flags and abortive close.
//!
//! DREAM intercepts the public `prim_socket` functions, before OTP's Erlang
//! wrapper encodes message-flag lists. The native host must therefore perform
//! that encoding itself and pass the resulting mask to `send(2)`, `recv(2)`,
//! `sendto(2)`, `recvfrom(2)`, `sendmsg(2)`, and `recvmsg(2)`. These probes use
//! `peek` and `oob`, whose effects are observable without inspecting a host
//! descriptor, and lock the invalid-flag result shape.
//!
//! The close probe covers `SO_LINGER {true, 0}`. OTP closes such a connected
//! stream abortively, so its peer observes `econnreset`, not an orderly
//! `closed` result. This specifically guards the Tokio split-write-half drop
//! path, which otherwise performs `shutdown(SHUT_WR)` before the descriptor's
//! linger setting can produce an RST.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell +S 2
main(_) ->
    p("udp_peek", fun udp_peek/0),
    p("udp_integer_peek", fun udp_integer_peek/0),
    p("recvmsg_peek", fun recvmsg_peek/0),
    p("sendto_oob", fun sendto_oob/0),
    p("sendmsg_oob", fun sendmsg_oob/0),
    p("stream_oob", fun stream_oob/0),
    p("unknown_flag", fun unknown_flag/0),
    p("improper_flags", fun improper_flags/0),
    p("negative_flag", fun negative_flag/0),
    p("range_flag", fun range_flag/0),
    p("abortive_close", fun abortive_close/0),
    halt(0).

udp_pair() ->
    {ok, R} = socket:open(inet, dgram, udp),
    ok = socket:bind(R, #{family => inet, addr => loopback, port => 0}),
    {ok, Addr} = socket:sockname(R),
    {ok, S} = socket:open(inet, dgram, udp),
    {R, S, Addr}.

tcp_pair() ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := Port}} = socket:sockname(L),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
    {ok, A} = socket:accept(L, 2000),
    ok = socket:close(L),
    {A, C}.

payload({ok, {_Addr, Bin}}) -> {ok, Bin};
payload(Other) -> Other.

udp_peek() ->
    {R, S, Addr} = udp_pair(),
    ok = socket:sendto(S, <<"peek-list">>, Addr),
    Peek = payload(socket:recvfrom(R, 0, [peek], 2000)),
    Next = payload(socket:recvfrom(R, 0, [], 2000)),
    socket:close(S), socket:close(R),
    {Peek, Next}.

udp_integer_peek() ->
    %% MSG_PEEK is 2 on every POSIX target supported by this crate. The public
    %% capability API intentionally returns booleans, so use the documented
    %% integer escape hatch directly.
    PeekFlag = 2,
    {R, S, Addr} = udp_pair(),
    ok = socket:sendto(S, <<"peek-int">>, Addr),
    Peek = payload(socket:recvfrom(R, 0, [PeekFlag], 2000)),
    Next = payload(socket:recvfrom(R, 0, [], 2000)),
    socket:close(S), socket:close(R),
    {is_integer(PeekFlag) andalso PeekFlag > 0, Peek, Next}.

recvmsg_peek() ->
    {R, S, Addr} = udp_pair(),
    ok = socket:sendto(S, <<"peek-msg">>, Addr),
    Peek = case socket:recvmsg(R, 64, 0, [peek], 2000) of
               {ok, #{iov := [Bin]}} -> {ok, Bin};
               Other -> Other
           end,
    Next = payload(socket:recvfrom(R, 0, [], 2000)),
    socket:close(S), socket:close(R),
    {Peek, Next}.

sendto_oob() ->
    {R, S, Addr} = udp_pair(),
    Result = socket:sendto(S, <<"x">>, Addr, [oob], 0),
    socket:close(S), socket:close(R),
    Result.

sendmsg_oob() ->
    {R, S, Addr} = udp_pair(),
    Result = socket:sendmsg(S, #{addr => Addr, iov => [<<"x">>]}, [oob], 0),
    socket:close(S), socket:close(R),
    Result.

stream_oob() ->
    {A, C} = tcp_pair(),
    Send = socket:send(C, <<"!">>, [oob], 2000),
    timer:sleep(50),
    Normal = socket:recv(A, 0, [], 0),
    Urgent = socket:recv(A, 0, [oob], 2000),
    socket:close(C), socket:close(A),
    {Send, Normal, Urgent}.

unknown_flag() ->
    {R, S, _Addr} = udp_pair(),
    Result = socket:recvfrom(R, 0, [dream_unknown], 0),
    socket:close(S), socket:close(R),
    Result.

improper_flags() ->
    {R, S, _Addr} = udp_pair(),
    try socket:recvfrom(R, 0, [peek | bad], 0)
    after socket:close(S), socket:close(R)
    end.

negative_flag() ->
    {R, S, _Addr} = udp_pair(),
    try socket:recvfrom(R, 0, [-1], 0)
    after socket:close(S), socket:close(R)
    end.

range_flag() ->
    {R, S, _Addr} = udp_pair(),
    try socket:recvfrom(R, 0, [1 bsl 100], 0)
    after socket:close(S), socket:close(R)
    end.

abortive_close() ->
    {A, C} = tcp_pair(),
    ok = socket:setopt(C, {socket, linger}, abort),
    ok = socket:close(C),
    timer:sleep(100),
    Result = socket:recv(A, 0, [], 2000),
    socket:close(A),
    Result.

p(Tag, Fun) ->
    Result = try Fun() catch Class:Reason -> {caught, Class, Reason} end,
    io:format("~s|~0p~n", [Tag, Result]).
"#;

#[test]
fn dream_socket_flags_and_abortive_close_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("socket-flags-linger");
    let script = dir.join("driver.escript");
    std::fs::write(&script, DRIVER).expect("write socket flag driver");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);
    assert_eq!(otp_lines.len(), 11, "OTP probe did not complete:\n{otp}");
    assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream,
        "modern socket message flags and abortive linger close",
    );
}

//! Differential coverage for the packet types whose header carries the length:
//! `cdr`, `fcgi`, `sunrm` and `tpkt`, through `erlang:decode_packet/3` and
//! through classic `gen_tcp` sockets.
//!
//! `packet_parser.c` frames each type from its header: a CORBA GIOP message
//! size in the byte order its flags name (`cdr`), a FastCGI content length plus
//! padding that the body leaves out (`fcgi`), a Sun RPC record length under the
//! record-end bit (`sunrm`), and an RFC 1006 length that counts its own header
//! (`tpkt`). The total is a C `int`, so one past `INT_MAX` is invalid. The
//! inet driver uses the same parser and answers a packet it rejects with
//! `emsgsize`.
//!
//! The driver also bounds what it holds by its receive buffer: a line is cut
//! at the buffer, and an HTTP line longer than the buffer fails unless
//! `packet_size` allows more.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    decode(),
    [socket(M) || M <- [cdr, fcgi, sunrm, tpkt]],
    buffer_bound(),
    halt(0).

%% erlang:decode_packet/3: complete, partial, oversized and malformed input.
decode() ->
    Cases = [
        {cdr, <<"GIOP",1,2,0,0,0,0,0,3,"abcX">>, []},
        {cdr, <<"GIOP",1,2,1,0,3,0,0,0,"abc">>, []},
        {cdr, <<"GIOP",1,2,1,0,3>>, []},
        {cdr, <<"GIOP",1,2,1,0,3,0,0,0,"ab">>, []},
        {cdr, <<"GIOP",1,2,1,0,3,0,0,0,"abc">>, [{packet_size,2}]},
        {cdr, <<"GIOP",1,2,0,0,16#7f,16#ff,16#ff,16#f3>>, []},
        {cdr, <<"GIOP",1,2,0,0,16#7f,16#ff,16#ff,16#f4>>, []},
        {cdr, <<"GIOX",1,2,1,0,3,0,0,0,"abc">>, []},
        {fcgi, <<1,1,0,1,0,3,2,0,"abcpprest">>, []},
        {fcgi, <<1,1,0>>, []},
        {fcgi, <<1,1,0,1,0,3,2,0,"abcp">>, []},
        {fcgi, <<1,1,0,1,0,3,2,0,"abcpp">>, [{packet_size,4}]},
        {fcgi, <<1,1,0,1,0,3,2,0,"abcpp">>, [{packet_size,5}]},
        {fcgi, <<2,1,0,1,0,3,2,0,"abcpp">>, []},
        {sunrm, <<1:1,3:31,"abcX">>, []},
        {sunrm, <<0,0>>, []},
        {sunrm, <<0:1,3:31,"ab">>, []},
        {sunrm, <<0:1,3:31,"abc">>, [{packet_size,2}]},
        {sunrm, <<16#7f,16#ff,16#ff,16#fb>>, []},
        {sunrm, <<16#ff,16#ff,16#ff,16#ff>>, []},
        {tpkt, <<3,0,7:16,"abcd">>, []},
        {tpkt, <<3,0,4:16,"x">>, []},
        {tpkt, <<3,0>>, []},
        {tpkt, <<3,0,7:16,"ab">>, []},
        {tpkt, <<3,0,7:16,"abc">>, [{packet_size,2}]},
        {tpkt, <<3,0,7:16,"abc">>, [{packet_size,3}]},
        {tpkt, <<3,0,3:16>>, []},
        {tpkt, <<2,0,7:16,"abc">>, []}
    ],
    [io:format("decode ~w ~w ~w ~w~n", [T, B, O, erlang:decode_packet(T, B, O)])
     || {T, B, O} <- Cases].

frames(cdr) ->
    {[<<"GIOP",1,2,0,0,0,0,0,3,"abc">>, <<"GIOP",1,2,1,7,5,0,0,0,"hello">>],
     [<<"GIOP",1,2,0,0,0,0,0,3,"abc">>, <<"GIOP",1,2,1,7,5,0,0,0,"hello">>],
     <<"GIOP",1,2,0,0,0,0,0,9,"abcdefghi">>, <<"GIOX",1,2,0,0,0,0,0,1,"a">>};
frames(fcgi) ->
    {[<<1,1,0,1,0,3,2,0,"abc","pp">>, <<1,5,0,2,0,0,0,0>>],
     [<<1,1,0,1,0,3,2,0,"abc">>, <<1,5,0,2,0,0,0,0>>],
     <<1,1,0,1,0,9,0,0,"abcdefghi">>, <<2,1,0,1,0,1,0,0,"a">>};
frames(sunrm) ->
    {[<<1:1,3:31,"abc">>, <<0:1,0:31>>],
     [<<1:1,3:31,"abc">>, <<0:1,0:31>>],
     <<1:1,9:31,"abcdefghi">>, none};
frames(tpkt) ->
    {[<<3,0,7:16,"abc">>, <<3,0,4:16>>],
     [<<3,0,7:16,"abc">>, <<3,0,4:16>>],
     <<3,0,13:16,"abcdefghi">>, <<2,0,5:16,"a">>}.

pair(ServerOpts) ->
    {ok, L} = gen_tcp:listen(0, [binary,{active,false},{reuseaddr,true},{ip,{127,0,0,1}}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary,{active,false},{nodelay,true}], 3000),
    {ok, S} = gen_tcp:accept(L, 3000),
    ok = inet:setopts(S, ServerOpts),
    gen_tcp:close(L),
    {S, C}.

%% One write per byte, with a pause after each so they arrive apart.
dribble(C, Bin) ->
    [begin ok = gen_tcp:send(C, <<B>>), timer:sleep(20) end || <<B>> <= Bin],
    ok.

socket(M) ->
    {Wire, Bodies, Big, Bad} = frames(M),
    [First | Rest] = Wire,
    %% Passive: the first packet split byte by byte, the others coalesced.
    {S1, C1} = pair([{packet,M}]),
    dribble(C1, First),
    ok = gen_tcp:send(C1, Rest),
    Got = [gen_tcp:recv(S1, 0, 3000) || _ <- Bodies],
    Idle = gen_tcp:recv(S1, 0, 50),
    %% Sends on a header-framed socket are written as they are.
    ok = gen_tcp:send(S1, <<"xyz">>),
    Echo = gen_tcp:recv(C1, 3, 3000),
    out(M, passive, [Got =:= [{ok,B} || B <- Bodies], Idle, Echo]),
    %% A partial packet, then the peer closes.
    ok = gen_tcp:send(C1, binary:part(First, 0, byte_size(First) - 1)),
    timer:sleep(50),
    gen_tcp:close(C1),
    out(M, partial_close, [gen_tcp:recv(S1, 0, 3000), gen_tcp:recv(S1, 0, 100)]),
    gen_tcp:close(S1),
    %% Active: coalesced packets, then a split one.
    {S2, C2} = pair([{packet,M},{active,true}]),
    ok = gen_tcp:send(C2, Wire),
    dribble(C2, First),
    Msgs = [receive {tcp, S2, D} -> D after 3000 -> timeout end || _ <- [1, 2, 3]],
    gen_tcp:close(C2),
    Closed = receive {tcp_closed, S2} -> closed after 3000 -> timeout end,
    out(M, active, [Msgs =:= Bodies ++ [hd(Bodies)], Closed]),
    gen_tcp:close(S2),
    %% Active once delivers one packet per setopts.
    {S3, C3} = pair([{packet,M},{active,once}]),
    ok = gen_tcp:send(C3, Wire),
    O1 = receive {tcp, S3, D1} -> D1 after 3000 -> timeout end,
    O2 = receive {tcp, S3, _} -> extra after 100 -> none end,
    ok = inet:setopts(S3, [{active,once}]),
    O3 = receive {tcp, S3, D3} -> D3 after 3000 -> timeout end,
    out(M, once, [[O1, O3] =:= Bodies, O2]),
    gen_tcp:close(C3), gen_tcp:close(S3),
    %% packet_size below the body fails the packet; at the body it passes.
    {S4, C4} = pair([{packet,M},{packet_size,4}]),
    ok = gen_tcp:send(C4, Big),
    out(M, oversized, [gen_tcp:recv(S4, 0, 3000), gen_tcp:recv(S4, 0, 100)]),
    gen_tcp:close(C4), gen_tcp:close(S4),
    {S5, C5} = pair([{packet,M},{packet_size,4},{active,true}]),
    ok = gen_tcp:send(C5, Big),
    out(M, oversized_active, [terminals(S5, 2)]),
    gen_tcp:close(C5), gen_tcp:close(S5),
    {S6, C6} = pair([{packet,M},{packet_size,9}]),
    ok = gen_tcp:send(C6, Big),
    out(M, exact_size, [gen_tcp:recv(S6, 0, 3000) =:= {ok, Big}]),
    gen_tcp:close(C6), gen_tcp:close(S6),
    %% A header the type rejects.
    case Bad of
        none -> ok;
        _ ->
            {S7, C7} = pair([{packet,M}]),
            ok = gen_tcp:send(C7, Bad),
            out(M, bad_header, [gen_tcp:recv(S7, 0, 3000)]),
            gen_tcp:close(C7), gen_tcp:close(S7)
    end,
    %% The statistics count whole packets, padding included.
    {S8, C8} = pair([{packet,M}]),
    ok = gen_tcp:send(C8, Wire),
    _ = [gen_tcp:recv(S8, 0, 3000) || _ <- Bodies],
    {ok, Stat} = inet:getstat(S8, [recv_cnt, recv_oct, recv_max]),
    out(M, stat, [inet:getopts(S8, [packet, packet_size]), Stat]),
    gen_tcp:close(C8), gen_tcp:close(S8).

%% What the driver may hold is bounded by its receive buffer.
buffer_bound() ->
    Long = <<"X-Long: ", (binary:copy(<<"v">>, 90))/binary, "\r\n">>,
    Request = <<"GET / HTTP/1.1\r\n", Long/binary, "\r\n">>,
    Lines = <<"short\n", (binary:copy(<<"w">>, 90))/binary, "\n">>,
    [begin
         {S, C} = pair([{packet,Mode},{buffer,64}|Opts]),
         ok = gen_tcp:send(C, Bytes),
         timer:sleep(100),
         io:format("buffer ~w ~w ~w~n", [Mode, Opts, recv_all(S, 4)]),
         gen_tcp:close(S), gen_tcp:close(C)
     end
     || {Mode, Opts, Bytes} <- [{http_bin, [], Request},
                                {http_bin, [{packet_size,200}], Request},
                                {line, [], Lines},
                                {line, [{packet_size,80}], Lines}]].

recv_all(_, 0) -> [];
recv_all(S, N) ->
    case gen_tcp:recv(S, 0, 200) of
        {ok, P} -> [P | recv_all(S, N - 1)];
        E -> [E]
    end.

terminals(S, N) ->
    [receive {Tag, S, R} -> {Tag, R}; {Tag, S} -> Tag after 3000 -> timeout end
     || _ <- lists:seq(1, N)].

out(M, Case, Values) ->
    io:format("~w ~w ~w~n", [M, Case, Values]).
"#;

fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp = Command::new(tool_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("run OTP header packet probe");
    let dream = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run DREAM header packet probe");
    assert!(otp.status.success(), "OTP probe failed: {otp:?}");
    assert!(dream.status.success(), "DREAM probe failed: {dream:?}");
    (
        String::from_utf8_lossy(&otp.stdout).into_owned(),
        String::from_utf8_lossy(&dream.stdout).into_owned(),
    )
}

fn write_probe() -> TempFile {
    executable_tempfile("inet-header-packet", ".escript", PROBE)
}

fn lines_starting<'a>(output: &'a str, prefix: &str) -> Vec<&'a str> {
    output.lines().filter(|l| l.starts_with(prefix)).collect()
}

#[test]
fn header_packet_types_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe();
    let (otp, dream) = run_both(&otp_root, &script);

    // The pinned baseline for the decoding rules the module doc names.
    let decoded = lines_starting(&otp, "decode ");
    assert_eq!(decoded.len(), 28, "decode cases: {otp}");
    for (case, want) in [
        (1, "{ok,<<71,73,79,80,1,2,1,0,3,0,0,0,97,98,99>>,<<>>}"),
        (5, "{more,2147483647}"),
        (6, "{error,invalid}"),
        (8, "{ok,<<1,1,0,1,0,3,2,0,97,98,99>>,<<114,101,115,116>>}"),
        (14, "{ok,<<128,0,0,3,97,98,99>>,<<88>>}"),
        (19, "{error,invalid}"),
        (26, "{error,invalid}"),
    ] {
        assert!(
            decoded[case].ends_with(want),
            "pinned OTP decode_packet baseline changed: {}",
            decoded[case]
        );
    }
    for m in ["cdr", "fcgi", "sunrm", "tpkt"] {
        let lines = lines_starting(&otp, &format!("{m} "));
        assert!(
            lines.contains(
                &format!("{m} passive [true,{{error,timeout}},{{ok,<<120,121,122>>}}]").as_str()
            ),
            "pinned OTP {m} passive baseline changed: {lines:?}"
        );
        assert!(
            lines.contains(
                &format!("{m} oversized_active [[{{tcp_error,emsgsize}},tcp_closed]]").as_str()
            ),
            "pinned OTP {m} oversized baseline changed: {lines:?}"
        );
    }
    let buffer = lines_starting(&otp, "buffer ");
    assert!(
        buffer[0].ends_with("{error,emsgsize}]"),
        "pinned OTP HTTP buffer bound changed: {buffer:?}"
    );

    assert_eq!(
        dream.lines().collect::<Vec<_>>(),
        otp.lines().collect::<Vec<_>>(),
        "DREAM header packet framing diverged from OTP"
    );
}

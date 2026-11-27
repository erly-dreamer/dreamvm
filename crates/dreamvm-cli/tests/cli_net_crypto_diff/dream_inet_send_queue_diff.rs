//! Differential coverage for the classic TCP output queue when the peer stops
//! reading.
//!
//! `inet_drv.c` writes what the socket takes and queues the rest. A send onto
//! a queue at or past the high watermark marks the port busy and blocks its
//! caller until the queue drains to the low watermark, or until `send_timeout`
//! answers `{error, timeout}`. The queued bytes stay queued after a timeout;
//! `send_timeout_close` closes the socket instead, which an active owner hears
//! as `{tcp_closed, S}`. A zero `send_timeout` answers `timeout` at once. A
//! send after a write shutdown that still waits for queued bytes fails at once;
//! on an active socket the port is gone by the time that failure arrives, so
//! the next send answers `closed` and `inet:getopts/2` answers `einval`. A
//! writer far ahead of a slow reader goes through many partial writes, and
//! every byte still arrives once, in order.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    blocked(passive, false),
    blocked(passive, true),
    blocked(active, true),
    blocked(active, false),
    zero_timeout(),
    shutdown_queued(),
    in_order(),
    halt(0).

%% A peer that never reads, behind small socket buffers.
pair(ClientOpts) ->
    {ok, L} = gen_tcp:listen(0, [binary,{active,false},{reuseaddr,true},{ip,{127,0,0,1}},
                                 {recbuf,4096}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port,
                              [binary,{active,false},{sndbuf,4096}|ClientOpts], 3000),
    {ok, S} = gen_tcp:accept(L, 3000),
    gen_tcp:close(L),
    {S, C}.

%% Closes without waiting for a queue the peer will never read.
close(S, C) ->
    _ = inet:setopts(C, [{linger,{true,0}}]),
    gen_tcp:close(C),
    gen_tcp:close(S).

%% Sends until a send fails, at most Max times.
fill(C, Chunk, N, Max) when N < Max ->
    case gen_tcp:send(C, Chunk) of
        ok -> fill(C, Chunk, N + 1, Max);
        Error -> {N, Error}
    end;
fill(_, _, N, _) -> {N, gave_up}.

blocked(Active, Close) ->
    {S, C} = pair([{send_timeout,200},{send_timeout_close,Close},{active,Active =:= active}]),
    {Sent, Error} = fill(C, binary:copy(<<"z">>, 65536), 0, 4096),
    Next = gen_tcp:send(C, <<"more">>),
    Msgs = drain(C),
    Opts = inet:getopts(C, [send_timeout, send_timeout_close]),
    io:format("blocked ~w ~w ~w ~w ~w ~w ~w~n", [Active, Close, Sent > 0, Error, Next, Msgs, Opts]),
    close(S, C).

drain(C) ->
    receive {tcp_closed, C} -> [tcp_closed | drain(C)];
            {tcp_error, C, R} -> [{tcp_error, R} | drain(C)]
    after 200 -> []
    end.

zero_timeout() ->
    {S, C} = pair([{send_timeout,0}]),
    {Sent, Error} = fill(C, binary:copy(<<"z">>, 65536), 0, 4096),
    Next = gen_tcp:send(C, <<"more">>),
    {ok, [{send_pend, Pending}]} = inet:getstat(C, [send_pend]),
    io:format("zero ~w ~w ~w ~w~n", [Sent > 0, Error, Next, Pending > 0]),
    close(S, C).

%% Sends after `shutdown(C, write)` waits behind queued bytes, repeated
%% because the port ends while the failing send's caller may already run.
shutdown_queued() ->
    Results = [shutdown_queued_once() || _ <- lists:seq(1, 20)],
    io:format("shutdown_queued ~w~n", [lists:usort(Results)]).

shutdown_queued_once() ->
    {S, C} = pair([{active,true},{high_watermark,1 bsl 20},{low_watermark,1 bsl 19}]),
    Chunk = binary:copy(<<"z">>, 65536),
    Queued = lists:usort([gen_tcp:send(C, Chunk) || _ <- lists:seq(1, 4)]),
    Shutdown = gen_tcp:shutdown(C, write),
    Failed = gen_tcp:send(C, <<"x">>),
    Next = gen_tcp:send(C, <<"y">>),
    Opts = inet:getopts(C, [active]),
    Msgs = receive {tcp_closed, C} -> [tcp_closed] after 1000 -> [] end,
    More = receive {tcp_closed, C} -> again; {tcp_error, C, R} -> R after 0 -> none end,
    close(S, C),
    {Queued, Shutdown, Failed, Next, Opts, Msgs, More}.

%% A writer 4 MiB ahead of a reader that starts late: every byte arrives in order.
in_order() ->
    {S, C} = pair([]),
    Chunks = [<<I:32, (binary:copy(<<(I rem 251)>>, 8188))/binary>> || I <- lists:seq(1, 512)],
    Parent = self(),
    spawn_link(fun() -> Parent ! {sent, lists:usort([gen_tcp:send(C, Ch) || Ch <- Chunks])} end),
    timer:sleep(100),
    Want = iolist_to_binary(Chunks),
    Got = read_all(S, byte_size(Want), []),
    Sent = receive {sent, R} -> R after 10000 -> timeout end,
    io:format("in_order ~w ~w ~w~n", [Sent, byte_size(Got), Got =:= Want]),
    gen_tcp:close(C), gen_tcp:close(S).

read_all(_, 0, Acc) -> iolist_to_binary(lists:reverse(Acc));
read_all(S, Left, Acc) ->
    {ok, B} = gen_tcp:recv(S, 0, 5000),
    read_all(S, Left - byte_size(B), [B | Acc]).
"#;

fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp = Command::new(tool_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("run OTP send queue probe");
    let dream = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run DREAM send queue probe");
    assert!(otp.status.success(), "OTP probe failed: {otp:?}");
    assert!(dream.status.success(), "DREAM probe failed: {dream:?}");
    (
        String::from_utf8_lossy(&otp.stdout).into_owned(),
        String::from_utf8_lossy(&dream.stdout).into_owned(),
    )
}

fn write_probe() -> TempFile {
    executable_tempfile("inet-send-queue", ".escript", PROBE)
}

#[test]
fn blocked_sends_and_partial_writes_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe();
    let (otp, dream) = run_both(&otp_root, &script);

    assert_eq!(
        otp.lines().collect::<Vec<_>>(),
        [
            "blocked passive false true {error,timeout} {error,timeout} [] \
             {ok,[{send_timeout,200},{send_timeout_close,false}]}",
            "blocked passive true true {error,timeout} {error,enotconn} [] \
             {ok,[{send_timeout,200},{send_timeout_close,true}]}",
            "blocked active true true {error,timeout} {error,closed} [tcp_closed] {error,einval}",
            "blocked active false true {error,timeout} {error,timeout} [] \
             {ok,[{send_timeout,200},{send_timeout_close,false}]}",
            "zero true {error,timeout} {error,timeout} true",
            "shutdown_queued [{[ok],ok,{error,closed},{error,closed},{error,einval},[tcp_closed],none}]",
            "in_order [ok] 4194304 true",
        ],
        "pinned OTP send queue baseline changed"
    );
    assert_eq!(dream, otp, "DREAM send queue behavior diverged from OTP");
}

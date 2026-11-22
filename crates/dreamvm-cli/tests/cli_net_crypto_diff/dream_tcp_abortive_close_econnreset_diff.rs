//! Classic TCP abortive-close and `show_econnreset` differential.
//!
//! `gen_tcp:close/1` on a socket with `SO_LINGER {true, 0}` has to abort the
//! connection, so the peer observes a reset rather than an orderly EOF. Tokio's
//! owned write half performs an implicit `shutdown(SHUT_WR)` on drop unless the
//! owner suppresses that half-close, which would turn the abort into a FIN.
//!
//! OTP gates how the peer observes the reset. With `show_econnreset` disabled,
//! the reset follows the ordinary closed path. With the option enabled, passive
//! receive and send report `econnreset`, while active receive emits `tcp_error`
//! followed by `tcp_closed`. Graceful-close controls ensure the implementation
//! does not report every close as a reset.
//!
//! Authority is the repository-pinned OTP 29.0.5 tag: `tcp_recv`,
//! `tcp_recv_closed`, `tcp_recv_error`, `tcp_send_error`,
//! `tcp_send_or_shutdown_error`, and `tcp_inet_stop` in
//! `erts/emulator/drivers/common/inet_drv.c`, plus the `econnreset` group in
//! `lib/kernel/test/gen_tcp_misc_SUITE.erl`. Every retry and receive below has
//! a fixed attempt or millisecond bound; no row depends on an unbounded sleep.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([]) ->
    emit(passive_abort_default, passive_after(false, {true, 0}, <<>>)),
    emit(passive_abort_shown, passive_after(true, {true, 0}, <<>>)),
    emit(active_abort_default, active_after(false)),
    emit(active_abort_shown, active_after(true)),
    emit(passive_graceful_default, passive_after(false, none, <<>>)),
    emit(passive_graceful_shown, passive_after(true, none, <<>>)),
    emit(positive_linger_data, passive_after(true, {true, 2}, <<"payload">>)),
    emit(send_abort_default, send_after(false)),
    emit(send_abort_shown, send_after(true)),
    emit(explicit_shutdown_shown, send_after_shutdown()),
    emit(active_once_abort_shown, active_exhausted_after(true, once)),
    emit(active_n_abort_shown, active_exhausted_after(true, 1)),
    emit(exit_false_abort_default, exit_false_after(false)),
    emit(exit_false_abort_shown, exit_false_after(true)),
    halt(0).

passive_after(Show, Linger, Payload) ->
    {A, C} = pair(Show, Linger),
    maybe_send(C, Payload),
    ok = gen_tcp:close(C),
    First = case Payload of
                <<>> -> recv_terminal(A, 40);
                _ -> {gen_tcp:recv(A, byte_size(Payload), 2000),
                      recv_terminal(A, 40)}
            end,
    Second = gen_tcp:recv(A, 0, 50),
    Send = gen_tcp:send(A, <<"after">>),
    catch gen_tcp:close(A),
    {First, Second, Send}.

active_after(Show) ->
    {A, C} = pair(Show, {true, 0}),
    ok = inet:setopts(A, [{active, true}]),
    ok = gen_tcp:close(C),
    Result = collect(A, [], 2000),
    catch gen_tcp:close(A),
    Result.

send_after(Show) ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}, {reuseaddr, true}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port,
                              [binary, {active, false}, {show_econnreset, Show}]),
    {ok, A} = gen_tcp:accept(L, 5000),
    ok = gen_tcp:close(L),
    ok = inet:setopts(A, [{linger, {true, 0}}]),
    ok = gen_tcp:close(A),
    First = send_terminal(C, 40),
    Recv = gen_tcp:recv(C, 0, 50),
    Second = gen_tcp:send(C, <<"after">>),
    FinalRecv = gen_tcp:recv(C, 0, 50),
    catch gen_tcp:close(C),
    {First, Recv, Second, FinalRecv}.

send_after_shutdown() ->
    {A, C} = pair(false, none),
    ok = inet:setopts(C, [{show_econnreset, true}]),
    Shutdown = gen_tcp:shutdown(C, write),
    First = send_terminal(C, 4),
    Recv = gen_tcp:recv(C, 0, 50),
    Second = gen_tcp:send(C, <<"after">>),
    catch gen_tcp:close(A),
    catch gen_tcp:close(C),
    {Shutdown, First, Recv, Second}.

active_exhausted_after(Show, Mode) ->
    {A, C} = pair(Show, {true, 0}),
    ok = inet:setopts(A, [{active, Mode}]),
    ok = gen_tcp:send(C, <<"credit">>),
    Data = receive {tcp, A, <<"credit">>} -> data after 2000 -> data_timeout end,
    Passive = case Mode of
                  once -> none;
                  _ -> receive {tcp_passive, A} -> passive
                       after 2000 -> passive_timeout
                       end
    end,
    ok = gen_tcp:close(C),
    First = gen_tcp:recv(A, 0, 2000),
    Second = gen_tcp:recv(A, 0, 50),
    catch gen_tcp:close(A),
    {Data, Passive, First, Second}.

exit_false_after(Show) ->
    {A, C} = pair(Show, {true, 0}),
    ok = inet:setopts(A, [{exit_on_close, false}]),
    ok = gen_tcp:close(C),
    First = recv_reset_terminal(A, 40),
    Second = gen_tcp:recv(A, 0, 50),
    Third = gen_tcp:recv(A, 0, 50),
    catch gen_tcp:close(A),
    {First, Second, Third}.

pair(Show, Linger) ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}, {reuseaddr, true},
                                 {show_econnreset, Show}]),
    {ok, Port} = inet:port(L),
    ConnectOpts = case Linger of
                      none -> [binary, {active, false}];
                      _ -> [binary, {active, false}, {linger, Linger}]
                  end,
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port, ConnectOpts),
    {ok, A} = gen_tcp:accept(L, 5000),
    ok = gen_tcp:close(L),
    {A, C}.

maybe_send(_S, <<>>) -> ok;
maybe_send(S, Payload) -> ok = gen_tcp:send(S, Payload).

recv_terminal(_S, 0) -> {error, retry_exhausted};
recv_terminal(S, N) ->
    case gen_tcp:recv(S, 0, 50) of
        {error, timeout} -> recv_terminal(S, N - 1);
        Result -> Result
    end.

recv_reset_terminal(_S, 0) -> {error, retry_exhausted};
recv_reset_terminal(S, N) ->
    case gen_tcp:recv(S, 0, 50) of
        {error, timeout} -> recv_reset_terminal(S, N - 1);
        Result -> Result
    end.

send_terminal(_S, 0) -> {error, retry_exhausted};
send_terminal(S, N) ->
    case gen_tcp:send(S, <<"probe">>) of
        ok -> receive after 10 -> send_terminal(S, N - 1) end;
        Result -> Result
    end.

collect(S, Acc, Budget) ->
    receive
        {tcp_error, S, Reason} -> collect(S, Acc ++ [{error, Reason}], 500);
        {tcp_closed, S} -> Acc ++ [closed];
        {tcp, S, Data} -> collect(S, Acc ++ [{data, Data}], Budget)
    after Budget -> Acc ++ [no_message]
    end.

emit(Tag, Value) ->
    io:format("~p|~0p~n", [Tag, Value]).
"#;

#[test]
fn abortive_linger_close_reaches_the_peer_as_econnreset_like_otp() {
    let Some(otp) = otp_root() else {
        eprintln!(
            "skip: abortive_linger_close_reaches_the_peer_as_econnreset_like_otp \
             requires the mise-pinned OTP"
        );
        return;
    };
    let script = support::executable_tempfile("tcp-abortive-close", ".escript", DRIVER);

    let otp_out = run_otp_escript(&otp, &script, &[]);
    let dream_out = run_dream_escript(&otp, &script, &[]);

    let otp_lines = result_lines(&otp_out);
    let dream_lines = result_lines(&dream_out);
    assert_eq!(
        otp_lines.len(),
        14,
        "OTP abortive-close oracle was incomplete:\n{otp_out}"
    );
    assert!(
        otp_lines
            .iter()
            .any(|line| line.starts_with("passive_abort_shown|") && line.contains("econnreset")),
        "pinned OTP must surface an abortive close as econnreset, otherwise the \
         comparison is vacuous:\n{otp_out}"
    );
    assert!(
        otp_lines
            .iter()
            .any(|line| line.starts_with("passive_graceful_shown|") && line.contains("closed")),
        "pinned OTP must surface a graceful close as closed even with \
         show_econnreset enabled:\n{otp_out}"
    );
    assert!(
        otp_lines
            .iter()
            .any(|line| { line.starts_with("explicit_shutdown_shown|{ok,{error,econnreset}") }),
        "pinned OTP must keep EPIPE reset-gated after an immediate successful \
         shutdown(write):\n{otp_out}"
    );
    assert!(
        otp_lines.iter().any(|line| {
            line.starts_with(
                "active_once_abort_shown|{data,none,{error,econnreset},{error,enotconn}}",
            )
        }),
        "pinned OTP must retain an exhausted active-once reset for passive recv:\n{otp_out}"
    );
    assert!(
        otp_lines.iter().any(|line| {
            line.starts_with(
                "active_n_abort_shown|{data,passive,{error,econnreset},{error,enotconn}}",
            )
        }),
        "pinned OTP must retain an exhausted active-N reset for passive recv:\n{otp_out}"
    );
    assert!(
        otp_lines.iter().any(|line| {
            line.starts_with(
                "exit_false_abort_default|{{error,closed},{error,closed},{error,closed}}",
            )
        }),
        "pinned OTP must keep hidden reset reads closed with exit_on_close=false:\n{otp_out}"
    );
    assert!(
        otp_lines.iter().any(|line| {
            line.starts_with(
                "exit_false_abort_shown|{{error,econnreset},{error,closed},{error,closed}}",
            )
        }),
        "pinned OTP must report one shown reset then closed with exit_on_close=false:\n{otp_out}"
    );

    assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream_out,
        "abortive linger close and the show_econnreset gate",
    );
}
